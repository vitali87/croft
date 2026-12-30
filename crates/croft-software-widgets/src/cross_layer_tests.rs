//! Cross-layer integration tests covering interactions between `widgets`,
//! `testing`, `croft-software-formats`, and `croft-software-lang`.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use image::{Rgba, RgbaImage};
use serde_json::json;

use crate::dap::session::{DapSession, SourceBreakpoint, delve_test_request};
use crate::highlight::{LangKind, lang_for_language_id, normalised_language_id};
use crate::import_vscode::{Report, convert_settings};
use crate::iterm2_inline::{EXPLORER_SRC_SVG, IconInk, IconState, compose_icon_svg};
use crate::lsp::manager::{LspManager, is_on_path};
use crate::view_ipc::{extension_for, stage_stdin, stdin_extension};
use crate::vscode_settings::map_settings;

/// Build a zip with `n` empty stored members, through the crate the
/// reader uses, so the fixture cannot disagree with it about the format.
/// Decode a baked PNG back into RGBA8 pixels for assertions.
fn decode_png(png: &[u8]) -> RgbaImage {
    image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .unwrap()
        .to_rgba8()
}

fn any_python_completion_server_on_path() -> bool {
    is_on_path("basedpyright-langserver") || is_on_path("pyright-langserver") || is_on_path("ty")
}

fn drain_blocking<T>(mut poll: impl FnMut() -> Option<T>, timeout: Duration) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(r) = poll() {
            return Some(r);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn test_dlv() -> PathBuf {
    std::env::var_os("CROFT_TEST_DLV")
        .map(PathBuf::from)
        .or_else(|| crate::dap::install::dlv_program().ok())
        .expect("dlv")
}

/// #493: a recorded refusal reason stays scoped to the path that armed it
/// and never leaks onto a later open of the same file (once shrunken) or of
/// an unrelated file (after a failing open leaves the note armed).
#[test]
fn refusal_reason_is_scoped_to_path_and_never_goes_stale() {
    let dir = tempfile::tempdir().unwrap();

    // Same file: reload while over cap, shrink under cap, then Reopen as Hex.
    let shrinking = dir.path().join("shrinking.csv");
    std::fs::write(&shrinking, "a,b\n").unwrap();
    // Sparse beyond its first line, so no text.
    let file = std::fs::OpenOptions::new().write(true).open(&shrinking);
    file.unwrap()
        .set_len(crate::sheet::CSV_BYTES_CAP + 1)
        .unwrap();
    let is_cap_refusal = |status: &str| status.contains("too large");
    let mut e = crate::widgets::editor::Editor::new();
    e.open(&shrinking).unwrap();
    assert!(e.hex.is_some() && is_cap_refusal(&e.status));
    e.open(&shrinking).unwrap();
    std::fs::write(&shrinking, "a,b\n1,2\n").unwrap();
    e.open(&shrinking).unwrap();
    assert!(e.sheet.is_some(), "a grid once under the cap");
    e.open_hex(&shrinking).unwrap();
    assert!(
        !is_cap_refusal(&e.status),
        "stale cap reason must not explain it now: {}",
        e.status
    );

    // Unrelated file: a 60 MB UTF-16 `.csv` arms the note then fails
    // before reaching any viewer; a later `open_hex` on another file must
    // not inherit that note.
    let armed = dir.path().join("armed.csv");
    {
        let mut f = std::fs::File::create(&armed).unwrap();
        // The byte-order mark declares the head text, so neither the
        // NULs of UTF-16 nor the sparse tail route it to hex instead
        // of bailing. Sparse beyond the head, so the fixture still
        // costs nothing.
        let mut head = vec![0xFF, 0xFE];
        for unit in "plain text head, not binary\n".encode_utf16() {
            head.extend_from_slice(&unit.to_le_bytes());
        }
        f.write_all(&head).unwrap();
        f.set_len(60 * 1024 * 1024).unwrap();
    }
    let mut e = crate::widgets::editor::Editor::new();
    assert!(e.open(&armed).is_err());
    let plain = dir.path().join("plain.bin");
    std::fs::write(&plain, [0u8, 1, 2, 3, 0, 255]).unwrap();
    e.open_hex(&plain).unwrap();
    assert!(
        !e.status.contains("too large"),
        "a note from another file must not explain this one: {}",
        e.status
    );
}

/// #225: light-theme ink stays readable and carries the theme's pill.
#[test]
fn light_theme_activity_icon_ink_and_pill_are_readable() {
    let light = crate::theme::Theme::from_id("light");
    let (r, g, b) = light.editor_bg_rgb();
    let bar = Rgba([r, g, b, 0xff]);
    let light_ink = IconInk::new(
        light.activity_icon_inactive_rgb(),
        light.activity_icon_active_rgb(),
        light.activity_icon_pill_rgb(),
    );
    let luma =
        |p: [u8; 4]| 0.299 * f32::from(p[0]) + 0.587 * f32::from(p[1]) + 0.114 * f32::from(p[2]);
    for state in [IconState::Inactive, IconState::Hovered, IconState::Active] {
        let decoded = decode_png(
            &compose_icon_svg(EXPLORER_SRC_SVG, 40, 40, state, light_ink, bar, 0).unwrap(),
        );
        assert!(
            decoded
                .enumerate_pixels()
                .any(|(x, _, p)| x >= 8 && luma(p.0) < 160.0),
            "{state:?} icon must stay readable on a light bar"
        );
        if state == IconState::Active {
            let (pr, pg, pb) = light.activity_icon_pill_rgb();
            assert!(
                (0..40).any(|y| decoded.get_pixel(0, y).0 == [pr, pg, pb, 0xff]),
                "selection bar must carry theme activeBorder"
            );
        }
    }
}

/// Every selectable editor language scope id and common alias round-trips
/// through `lang_for_language_id`.
#[test]
fn every_editor_language_id_maps_back_to_its_language() {
    for &lang in crate::widgets::editor::SELECTABLE_LANGUAGES {
        let id = crate::widgets::editor::language_scope_id(Some(lang));
        assert_eq!(lang_for_language_id(id), Some(lang), "{id}");
    }
    for (alias, lang) in [
        ("jsonc", LangKind::Json),
        ("bash", LangKind::Bash),
        ("C++", LangKind::Cpp),
        ("javascriptreact", LangKind::JavaScript),
    ] {
        assert_eq!(lang_for_language_id(alias), Some(lang), "{alias}");
    }
    assert_eq!(lang_for_language_id("jinja"), None);
    assert_eq!(normalised_language_id("Text"), "plaintext");
}

/// `editor.lineNumbers` / `files.autoSave` / `editor.renderWhitespace` map
/// valid modes (round-tripping whitespace through `WhitespaceMode`) and reject
/// unrecognised values.
#[test]
fn settings_enum_modes_round_trip_and_auto_save_modes() {
    use crate::widgets::editor::WhitespaceMode;

    for (mode, delay, focus) in [
        ("afterDelay", true, false),
        ("onFocusChange", false, true),
        ("onWindowChange", false, true),
        ("off", false, false),
    ] {
        let mut report = Report::default();
        convert_settings(&json!({ "files.autoSave": mode }), &mut report);
        assert_eq!(report.settings["auto_save"], json!(delay), "{mode}");
        assert_eq!(
            report.settings["auto_save_on_focus_change"],
            json!(focus),
            "{mode}"
        );
    }
    let mut bad_auto = Report::default();
    convert_settings(&json!({ "files.autoSave": "afterDelayy" }), &mut bad_auto);
    assert!(!bad_auto.settings.contains_key("auto_save"));
    assert!(!bad_auto.unmapped_settings.is_empty());

    for (vscode, expected, warns) in [
        ("none", "none", false),
        ("all", "all", false),
        ("selection", "selection", false),
        ("boundary", "none", true),
        ("trailing", "none", true),
    ] {
        let mut report = Report::default();
        convert_settings(&json!({ "editor.renderWhitespace": vscode }), &mut report);
        let stored = report.settings["render_whitespace"].as_str().unwrap();
        assert_eq!(stored, expected, "whitespace: {vscode}");
        assert_eq!(
            WhitespaceMode::from_pref(stored).pref_id(),
            stored,
            "{stored:?} must survive WhitespaceMode::from_pref"
        );
        assert_eq!(
            !report.warnings.is_empty(),
            warns,
            "whitespace warn: {vscode}"
        );
    }

    for (vscode, croft) in [
        (json!("off"), Some(json!("off"))),
        (json!("currentDocument"), Some(json!("currentDocument"))),
        (json!("matchingDocuments"), Some(json!("matchingDocuments"))),
        (json!("allDocuments"), Some(json!("allDocuments"))),
        (json!(true), Some(json!("matchingDocuments"))),
        (json!(false), Some(json!("off"))),
        (json!("everywhere"), None),
    ] {
        let mut report = Report::default();
        convert_settings(
            &json!({ "editor.wordBasedSuggestions": vscode }),
            &mut report,
        );
        assert_eq!(
            report.settings.get("word_based_suggestions"),
            croft.as_ref(),
            "wordBasedSuggestions={vscode}"
        );
    }

    for mode in ["on", "off", "relative", "interval"] {
        let (settings, unmapped, _) =
            map_settings(json!({ "editor.lineNumbers": mode }).as_object().unwrap());
        assert_eq!(settings["line_numbers"], json!(mode));
        assert!(unmapped.is_empty());
    }
    let (bad_ln, bad_ln_unmapped, _) = map_settings(
        json!({ "editor.lineNumbers": "sideways" })
            .as_object()
            .unwrap(),
    );
    assert!(bad_ln.is_empty());
    assert_eq!(bad_ln_unmapped.len(), 1, "{bad_ln_unmapped:?}");
}

// Reproduces the FULL real-app path for a file with a stray lone `\r`
// (the n-gram.py bug): opened through `Editor::open`, synced the way
// `sync_lsp` does (`lines.join("\n")`), then the batch applied via
// `Editor::apply_semantic_tokens`. The lone `\r` is a line break for the
// LSP but not for Rust's `str::lines`, so before the fix every token
// below it landed one row off and the body parameter went uncolored.
#[test]
fn editor_overlay_aligns_with_lsp_across_a_lone_cr() {
    if !any_python_completion_server_on_path() {
        eprintln!("SKIPPED: no basedpyright/pyright/ty on PATH");
        return;
    }
    let tmp = tempfile::tempdir().expect("tempdir");
    let root = tmp.path().canonicalize().expect("canonicalize");
    let file = root.join("mixed.py");
    // A lone `\r` (the `\n\r` after line 0) sits above the function, the
    // same shape as the real n-gram.py. Buffer lines after the fix:
    //   0:"x = 1"  1:""  2:"def calc(value):"  3:"    return value + 1"
    let disk = "x = 1\n\rdef calc(value):\n    return value + 1\n";
    std::fs::write(&file, disk).expect("write mixed");

    let mut editor = crate::widgets::editor::Editor::new();
    editor.open(&file).expect("open");
    // The lone CR must split a line so our numbering matches the server's.
    assert_eq!(
        editor.lines_for_test().len(),
        4,
        "lone CR must split a line"
    );
    let sent = editor.lines_for_test().join("\n");

    let manager = LspManager::new(root).expect("manager");
    manager.open_doc(file.clone(), sent);
    std::thread::sleep(Duration::from_millis(2500));
    manager.request_semantic_tokens(file.clone(), 0);
    let update = drain_blocking(|| manager.drain_semantic_tokens(), Duration::from_secs(30))
        .expect("semantic tokens arrived");

    // When ty is installed, the range-capable preference must route the
    // request to ty (instant on any workspace), not full-only basedpyright.
    // ty's legend uniquely carries `selfParameter`; basedpyright's does not.
    if is_on_path("ty") {
        assert!(
            update.legend.iter().any(|t| t == "selfParameter"),
            "ty (range-capable) must be preferred for semantic tokens; legend={:?}",
            update.legend
        );
    }

    editor.apply_semantic_tokens(update.path, update.data, update.legend, update.is_full);
    let overlay = editor.semantic_overlay_for_test();
    // The `value` reference in the body is on buffer line 3. It must carry
    // the parameter color there, and NOT bleed onto the wrong row.
    let orange = ratatui::style::Color::Rgb(0xd0, 0x87, 0x70);
    let colored_on = |line: usize| {
        overlay
            .get(line)
            .map(|s| s.iter().any(|sp| sp.style.fg == Some(orange)))
            .unwrap_or(false)
    };
    assert!(
        colored_on(3),
        "body parameter must be colored on its real row (line 3); overlay={overlay:?}"
    );
}

/// #1645: piped xz, bzip2, and zstd (including `pzstd` skippable frames)
/// are staged under the names of tar archives, which `Editor::open` gives to
/// the archives extension before its text-size guard.
#[test]
fn staged_compressed_archive_stdin_goes_to_the_archives_extension() {
    use crate::archive::{ArchiveKind, kind_from_ext};
    use crate::magic::Magic;

    let tmp = tempfile::tempdir().unwrap();
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut &[0; 1024][..], &mut xz).unwrap();
    let p = stage_stdin(tmp.path(), &xz, None).unwrap();
    let mut e = crate::widgets::editor::Editor::new();
    e.open(&p).unwrap();
    let wanted = e.wanted_viewer.expect("asks for its extension");
    assert_eq!(wanted.viewer, "archives/trees");

    for (magic, kind) in [
        (Magic::Xz, ArchiveKind::TarXz),
        (Magic::Bzip2, ArchiveKind::TarBz2),
        (Magic::Zstd, ArchiveKind::TarZst),
    ] {
        let name = format!("stdin.{}", extension_for(magic));
        assert_eq!(kind_from_ext(Path::new(&name)), Some(kind), "{name}");
    }
    let pzstd = b"\x50\x2a\x4d\x18\x04\x00\x00\x00skip\x28\xb5\x2f\xfd\x04\x00";
    assert_eq!(
        stdin_extension(pzstd, None).unwrap().as_deref(),
        Some("tzst")
    );
}

/// Debug-a-test for Go (#264): delve's test mode scoped with
/// `-test.run` stops in the chosen test, never at a breakpoint in a
/// sibling test that runs first when unscoped. Needs Go and `dlv`, so
/// it is ignored by default; run it with `--ignored`.
#[test]
#[ignore]
fn delve_test_mode_runs_only_the_chosen_test() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("go.mod"), "module t\n\ngo 1.21\n").unwrap();
    let file = tmp.path().join("a_test.go");
    std::fs::write(
        &file,
        "package t\n\nimport \"testing\"\n\n\
         func TestA(t *testing.T) {\n\tt.Log(\"a\")\n}\n\n\
         func TestB(t *testing.T) {\n\tt.Log(\"b\")\n}\n",
    )
    .unwrap();
    let file = file.canonicalize().unwrap();
    let dir = file.parent().unwrap().to_path_buf();
    let mut bps = BTreeMap::new();
    bps.insert(
        file.clone(),
        vec![SourceBreakpoint::plain(6), SourceBreakpoint::plain(10)],
    );
    let request = delve_test_request(&dir, &crate::testing::gotest::test_binary_args(".::TestB"));
    let mut s = DapSession::launch_delve(&test_dlv(), &dir, request, bps).expect("delve starts");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while s.current_location.is_none() && std::time::Instant::now() < deadline {
        s.poll();
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let (at, line) = s.current_location.clone().expect("a stop location");
    assert_eq!(line, 10, "stopped in TestB, not TestA");
    assert_eq!(at.canonicalize().unwrap(), file);
    s.disconnect();
}

/// Companion to `session::tests` (#1325): a pane-host socket path must never
/// be mistaken for a croft session socket.
#[test]
fn pane_host_socket_is_not_a_session_socket() {
    let sock = crate::pane_host::socket_for(&crate::pane_host::new_pane_id());
    let name = sock
        .file_name()
        .and_then(|s| s.to_str())
        .expect("pane socket file name");
    assert!(
        !crate::session::is_session_socket(name),
        "{name} must not look like a session socket"
    );
}

/// Companion to `git::tests` (#1238): a commit-headed unified diff builds a
/// side-by-side `DiffData` with the cleaned content lines.
#[test]
fn commit_file_diff_text_builds_side_by_side_view() {
    let raw = "commit 0123456789abcdef\nAuthor: Test <t@example.com>\n\n    Rename row 5\n\ndiff --git a/data.txt b/data.txt\n--- a/data.txt\n+++ b/data.txt\n@@ -4,3 +4,3 @@\n row 4\n-row 5\n+row FIVE\n row 6\n";
    let view = crate::widgets::diff::DiffData::build_side_by_side_from_git_text(
        PathBuf::from("data.txt"),
        raw,
    );
    assert!(
        view.left_lines.iter().any(|l| l == "row 5"),
        "{:?}",
        view.left_lines
    );
    assert!(
        view.right_lines.iter().any(|l| l == "row FIVE"),
        "{:?}",
        view.right_lines
    );
}
