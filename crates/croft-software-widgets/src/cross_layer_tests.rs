//! Cross-layer integration tests covering interactions between `widgets`,
//! `testing`, `croft-software-formats`, and `croft-software-lang`.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use image::{Rgba, RgbaImage};
use serde_json::json;

use crate::archive::{
    ArchiveKind, TAR_LIST_CAP, ZIP_LIST_CAP, extract_member, is_list_cap_refusal, list,
};
use crate::dap::session::{DapSession, SourceBreakpoint, delve_test_request};
use crate::docx::to_markdown;
use crate::highlight::{LangKind, lang_for_language_id, normalised_language_id};
use crate::import_vscode::{Report, convert_settings};
use crate::iterm2_inline::{EXPLORER_SRC_SVG, IconInk, IconState, compose_icon_svg};
use crate::lsp::manager::{LspManager, is_on_path};
use crate::view_ipc::{extension_for, stage_stdin, stdin_extension};
use crate::vscode_settings::map_settings;

/// Build a zip with `n` empty stored members, through the crate the
/// reader uses, so the fixture cannot disagree with it about the format.
fn write_zip_with_entries(path: &Path, n: usize) {
    let f = std::fs::File::create(path).unwrap();
    let mut z = zip::ZipWriter::new(f);
    let o =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for i in 0..n {
        z.start_file(i.to_string(), o).unwrap();
    }
    z.finish().unwrap();
}

/// #1645: the issue's tar of `proj/`, `proj/README.md` and `proj/main.rs`.
fn proj_tar() -> Vec<u8> {
    let mut t = tar::Builder::new(Vec::new());
    let mut dir = tar::Header::new_ustar();
    dir.set_entry_type(tar::EntryType::Directory);
    dir.set_size(0);
    dir.set_mode(0o700);
    dir.set_cksum();
    t.append_data(&mut dir, "proj/", std::io::empty()).unwrap();
    for (name, body) in [
        ("proj/README.md", "hello\n"),
        ("proj/main.rs", "fn main(){}\n"),
    ] {
        let mut hdr = tar::Header::new_ustar();
        hdr.set_size(body.len() as u64);
        hdr.set_mode(0o600);
        hdr.set_cksum();
        t.append_data(&mut hdr, name, body.as_bytes()).unwrap();
    }
    t.into_inner().unwrap()
}

/// `bytes` compressed as a `kind` stream, by the crates the reader
/// decodes with.
fn compressed(kind: ArchiveKind, bytes: &[u8]) -> Vec<u8> {
    match kind {
        ArchiveKind::TarXz => {
            let mut xz = Vec::new();
            lzma_rs::xz_compress(&mut std::io::Cursor::new(bytes), &mut xz).unwrap();
            xz
        }
        ArchiveKind::TarBz2 => {
            let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
            bz.write_all(bytes).unwrap();
            bz.finish().unwrap()
        }
        ArchiveKind::TarZst => {
            ruzstd::encoding::compress_to_vec(bytes, ruzstd::encoding::CompressionLevel::Fastest)
        }
        _ => unreachable!("{kind:?}"),
    }
}

/// Decode a baked PNG back into RGBA8 pixels for assertions.
fn decode_png(png: &[u8]) -> RgbaImage {
    image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .unwrap()
        .to_rgba8()
}

/// The preview's lines as plain text, through the same markdown renderer
/// `open_doc_preview` uses.
fn rendered(md: &str) -> Vec<String> {
    crate::markdown::render_markdown(
        md,
        crate::theme::Theme::default(),
        &mut crate::highlight::LangRegistry::new(),
    )
    .iter()
    .map(|l| {
        l.spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect::<String>()
    })
    .map(|l| l.trim_end().to_string())
    .collect()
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

/// #493: zip listing cap refuses over-cap zips before parsing, explains the
/// hex fallback via both extension and magic-sniff routes, admits files
/// exactly at the cap to the parser (`>`), and still lists ordinary jars.
#[test]
fn zip_list_cap_enforced_at_boundary_and_via_editor_routes() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("many.zip");
    // 80 bytes per member clears the cap while staying below the editor's
    // general 50 MB guard so only this cap can catch it.
    write_zip_with_entries(&p, (ZIP_LIST_CAP / 80) as usize);
    let size = std::fs::metadata(&p).unwrap().len();
    assert!(size > ZIP_LIST_CAP, "fixture: {size} bytes clears the cap");
    assert!(size < 50 * 1024 * 1024);

    let err = list(&p, ArchiveKind::Zip).unwrap_err();
    assert!(
        err.to_string().contains("too large to list"),
        "says why: {err}"
    );

    // By extension: opens in hex and explains why.
    let mut e = crate::widgets::editor::Editor::new();
    e.open(&p).unwrap();
    assert!(e.hex.is_some());
    assert!(e.archive.is_none());
    assert!(
        e.status.contains("too large to list"),
        "status says why it is hex: {}",
        e.status
    );

    // By magic sniff (extensionless): also refuses and falls back to hex.
    let noext = dir.path().join("noext");
    std::fs::rename(&p, &noext).unwrap();
    let mut e = crate::widgets::editor::Editor::new();
    e.open(&noext).unwrap();
    assert!(e.hex.is_some(), "sniffed as a zip, refused, still viewable");
    assert!(e.archive.is_none());

    // Exact boundary (`>`): sparse file at `ZIP_LIST_CAP` reaches the parser.
    let atcap = dir.path().join("atcap.zip");
    let f = std::fs::File::create(&atcap).unwrap();
    f.set_len(ZIP_LIST_CAP).unwrap();
    drop(f);
    let err = list(&atcap, ArchiveKind::Zip).unwrap_err();
    assert!(
        !err.to_string().contains("too large to list"),
        "at the cap the size gate must not fire: {err}"
    );

    // Ordinary jar under the cap (38k members) still lists cleanly.
    let ordinary = dir.path().join("ordinary.zip");
    write_zip_with_entries(&ordinary, 38_000);
    assert!(std::fs::metadata(&ordinary).unwrap().len() < ZIP_LIST_CAP);
    assert_eq!(
        list(&ordinary, ArchiveKind::Zip).unwrap().entries.len(),
        38_000
    );
}

/// #493, #198: a `.tar.gz` expanding past `TAR_LIST_CAP` and a raw `.tar`
/// larger than `TAR_LIST_CAP` both refuse to list and explain the hex
/// fallback when opened in the editor (magic route and extension route).
#[test]
fn tar_and_targz_list_caps_refuse_and_explain_in_hex_viewer() {
    let dir = tempfile::tempdir().unwrap();

    // Extensionless tar.gz whose decoded stream blows TAR_LIST_CAP.
    let bomb = dir.path().join("noext");
    {
        let f = std::fs::File::create(&bomb).unwrap();
        let gz = flate2::write::GzEncoder::new(f, flate2::Compression::fast());
        let mut t = tar::Builder::new(gz);
        let zeros = vec![0u8; (TAR_LIST_CAP / 4) as usize];
        for i in 0..5 {
            let mut hdr = tar::Header::new_gnu();
            hdr.set_size(zeros.len() as u64);
            hdr.set_cksum();
            t.append_data(&mut hdr, format!("z{i}.bin"), &zeros[..])
                .unwrap();
        }
        t.into_inner().unwrap().finish().unwrap();
    }
    assert!(
        std::fs::metadata(&bomb).unwrap().len() < 50 * 1024 * 1024,
        "compressed bomb stays under the editor's general cap"
    );
    let err = list(&bomb, ArchiveKind::TarGz).unwrap_err();
    assert!(err.to_string().contains("listing cap"), "{err}");
    let mut e = crate::widgets::editor::Editor::new();
    e.open(&bomb).unwrap();
    assert!(e.hex.is_some());
    assert!(
        is_list_cap_refusal(&e.status),
        "decoded cap refusal reaches the reader: {}",
        e.status
    );

    // Oversized sparse raw `.tar` with a ustar header (extension route).
    let big = dir.path().join("big.tar");
    {
        let mut header = [0u8; 512];
        header[..5].copy_from_slice(b"a.bin");
        header[257..262].copy_from_slice(b"ustar");
        std::fs::write(&big, header).unwrap();
        let f = std::fs::OpenOptions::new().write(true).open(&big).unwrap();
        f.set_len(TAR_LIST_CAP + 1).unwrap();
    }
    let err = list(&big, ArchiveKind::Tar).unwrap_err();
    assert!(err.to_string().contains("too large to list"), "{err}");
    let mut e = crate::widgets::editor::Editor::new();
    e.open(&big).unwrap();
    assert!(e.hex.is_some());
    assert!(
        is_list_cap_refusal(&e.status),
        "raw cap refusal reaches the reader: {}",
        e.status
    );
}

/// #493: a recorded refusal reason stays scoped to the path that armed it
/// and never leaks onto a later open of the same file (once shrunken) or of
/// an unrelated file (after a failing open leaves the note armed).
#[test]
fn refusal_reason_is_scoped_to_path_and_never_goes_stale() {
    let dir = tempfile::tempdir().unwrap();

    // Same file: reload while over cap, shrink under cap, then Reopen as Hex.
    let shrinking = dir.path().join("shrinking.zip");
    write_zip_with_entries(&shrinking, (ZIP_LIST_CAP / 80) as usize);
    let mut e = crate::widgets::editor::Editor::new();
    e.open(&shrinking).unwrap();
    assert!(e.hex.is_some() && is_list_cap_refusal(&e.status));
    e.open(&shrinking).unwrap();
    write_zip_with_entries(&shrinking, 10);
    e.open(&shrinking).unwrap();
    assert!(e.archive.is_some(), "lists once under the cap");
    e.open_hex(&shrinking).unwrap();
    assert!(
        !is_list_cap_refusal(&e.status),
        "stale cap reason must not explain it now: {}",
        e.status
    );

    // Unrelated file: a 60 MB UTF-16 `.zip` arms the note then fails
    // before reaching any viewer; a later `open_hex` on another file must
    // not inherit that note.
    let armed = dir.path().join("armed.zip");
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
        !e.status.contains("too large to list"),
        "a note from another file must not explain this one: {}",
        e.status
    );
}

/// #1645: `.tar.xz`, `.tar.bz2`, and `.tar.zst` browse with their three
/// members under every extension alias and with no extension, and extract
/// members cleanly.
#[test]
fn compressed_tars_list_and_extract_by_extension_and_content() {
    struct Case {
        kind: ArchiveKind,
        label: &'static str,
        names: &'static [&'static str],
    }
    let cases = [
        Case {
            kind: ArchiveKind::TarXz,
            label: "TAR.XZ",
            names: &["proj-1.0.tar.xz", "proj-1.0.txz", "release-asset"],
        },
        Case {
            kind: ArchiveKind::TarBz2,
            label: "TAR.BZ2",
            names: &[
                "proj-1.0.tar.bz2",
                "proj-1.0.tbz2",
                "proj-1.0.tbz",
                "bz2-asset",
            ],
        },
        Case {
            kind: ArchiveKind::TarZst,
            label: "TAR.ZST",
            names: &["proj-1.0.tar.zst", "proj-1.0.tzst", "zst-asset"],
        },
    ];

    let tmp = tempfile::tempdir().unwrap();
    let tar = proj_tar();
    for case in cases {
        let payload = compressed(case.kind, &tar);
        for name in case.names {
            let p = tmp.path().join(name);
            std::fs::write(&p, &payload).unwrap();
            let mut e = crate::widgets::editor::Editor::new();
            e.open(&p).unwrap();
            let view = e
                .archive
                .as_ref()
                .unwrap_or_else(|| panic!("{name} opens as an archive, not hex"));
            assert_eq!(view.kind.label(), case.label, "{name}");
            let members: Vec<&str> = view.entries.iter().map(|m| m.path.as_str()).collect();
            assert_eq!(
                members,
                ["proj/", "proj/README.md", "proj/main.rs"],
                "{name}"
            );
            let out =
                extract_member(&p, view.kind, "proj/main.rs", &tmp.path().join("out")).unwrap();
            assert_eq!(std::fs::read_to_string(out).unwrap(), "fn main(){}\n");
        }
    }
}

/// #1645: a V7 tar (no `ustar` magic, `tar --format=v7`) and an empty
/// tar (zero blocks) inside xz both list, where each fell through to hex.
#[test]
fn a_v7_or_empty_tar_xz_lists() {
    let tmp = tempfile::tempdir().unwrap();
    let mut t = tar::Builder::new(Vec::new());
    let body = "old\n";
    let mut hdr = tar::Header::new_old();
    hdr.set_size(body.len() as u64);
    hdr.set_mode(0o600);
    hdr.set_cksum();
    t.append_data(&mut hdr, "v7.txt", body.as_bytes()).unwrap();
    let v7 = t.into_inner().unwrap();
    assert_ne!(&v7[257..262], b"ustar");
    for (name, tar_bytes, want) in [
        ("v7.tar.xz", v7, &["v7.txt"][..]),
        ("empty.tar.xz", Vec::new(), &[][..]),
    ] {
        let p = tmp.path().join(name);
        std::fs::write(&p, compressed(ArchiveKind::TarXz, &tar_bytes)).unwrap();
        let mut e = crate::widgets::editor::Editor::new();
        e.open(&p).unwrap();
        let view = e
            .archive
            .as_ref()
            .unwrap_or_else(|| panic!("{name} opens as an archive, not hex"));
        assert_eq!(view.kind.label(), "TAR.XZ", "{name}");
        let names: Vec<&str> = view.entries.iter().map(|m| m.path.as_str()).collect();
        assert_eq!(names, want, "{name}");
    }
}

/// #1645: a `.tar.bz2` of several streams (`pbzip2`, `lbzip2`) and a
/// `.tar.zst` of several frames, each behind a skippable frame (`pzstd`),
/// list every member, as `tar` does, not only the first stream's.
#[test]
fn a_multi_stream_tar_bz2_or_tar_zst_lists_every_member() {
    let tmp = tempfile::tempdir().unwrap();
    let tar = proj_tar();
    // Mid-way through the second member's header.
    let (head, tail) = tar.split_at(700);
    for (name, kind) in [
        ("multi.tar.bz2", ArchiveKind::TarBz2),
        ("multi.tar.zst", ArchiveKind::TarZst),
    ] {
        let mut bytes = Vec::new();
        for part in [head, tail] {
            if kind == ArchiveKind::TarZst {
                bytes.extend_from_slice(&0x184D_2A50u32.to_le_bytes());
                bytes.extend_from_slice(&4u32.to_le_bytes());
                bytes.extend_from_slice(b"skip");
            }
            bytes.extend(compressed(kind, part));
        }
        let p = tmp.path().join(name);
        std::fs::write(&p, &bytes).unwrap();
        let view = list(&p, kind).unwrap();
        assert_eq!(view.entries.len(), 3, "{name}");
        // By content too (#1645 review): `pzstd` output opens with a
        // skippable frame, not the zstd magic.
        let bare = tmp.path().join(format!("{}-asset", kind.label()));
        std::fs::write(&bare, &bytes).unwrap();
        let mut e = crate::widgets::editor::Editor::new();
        e.open(&bare).unwrap();
        let opened = e.archive.as_ref().map(|a| (a.kind, a.entries.len()));
        assert_eq!(opened, Some((kind, 3)), "{name} without its extension");
    }
}

/// #1645 negative: compressed non-tar files (`.xz`, `.bz2`, `.zst`) are not
/// opened as archives.
#[test]
fn plain_compressed_non_tar_files_are_not_archives() {
    let tmp = tempfile::tempdir().unwrap();
    for (name, kind) in [
        ("notes.txt.xz", ArchiveKind::TarXz),
        ("notes.txt.bz2", ArchiveKind::TarBz2),
        ("notes.txt.zst", ArchiveKind::TarZst),
    ] {
        let p = tmp.path().join(name);
        std::fs::write(&p, compressed(kind, b"just some notes\n")).unwrap();
        let mut e = crate::widgets::editor::Editor::new();
        e.open(&p).unwrap();
        assert!(e.archive.is_none(), "{name}: not a tar, so not an archive");
    }
}

/// #1146: footnotes, annotations, tracked deletions, tabs, line breaks,
/// repeated spaces, and nested text boxes must not lose outer heading or
/// paragraph text or leak deleted/comment metadata.
#[test]
fn odt_preserves_text_around_footnotes_comments_deletions_and_whitespace() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("report.odt");
    let f = std::fs::File::create(&p).unwrap();
    let mut z = zip::ZipWriter::new(f);
    let o =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    z.start_file("content.xml", o).unwrap();
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content
  xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
  xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"
  xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0"
  xmlns:dc="http://purl.org/dc/elements/1.1/"
  office:version="1.2">
<office:body><office:text>
<text:tracked-changes><text:changed-region text:id="ct1"><text:deletion>
  <office:change-info><dc:creator>Bob</dc:creator></office:change-info>
  <text:p>Clause 4 is removed.</text:p>
</text:deletion></text:changed-region></text:tracked-changes>
<text:h text:outline-level="1">Quarterly results<text:note text:id="n1" text:note-class="footnote"><text:note-citation>1</text:note-citation><text:note-body><text:p>Draft.</text:p></text:note-body></text:note></text:h>
<text:p>Revenue grew 12% in Q3<text:note text:id="n2" text:note-class="footnote"><text:note-citation>2</text:note-citation><text:note-body><text:p>Unaudited figures.</text:p></text:note-body></text:note> and margins held.</text:p>
<text:p>The board approved the plan<office:annotation><dc:creator>Ann</dc:creator><dc:date>2026-09-30T10:00:00</dc:date><text:p>Check with legal</text:p></office:annotation> on Monday.</text:p>
<text:p>Owner<text:tab/>Alice<text:line-break/>Due<text:tab/>Friday</text:p>
<text:p>Keep<text:s text:c="3"/>gaps<text:s/>here.<draw:frame><draw:text-box><text:p>Side callout.</text:p></draw:text-box></draw:frame></text:p>
<text:p/>
<text:p>END</text:p>
</office:text></office:body></office:document-content>"#;
    z.write_all(xml.as_bytes()).unwrap();
    z.finish().unwrap();

    let md = to_markdown(&p, tmp.path()).expect("recognised");
    assert!(md.contains("# Quarterly results\\[1\\]"), "{md}");
    assert!(
        md.contains("Revenue grew 12% in Q3\\[2\\] and margins held."),
        "{md}"
    );
    assert!(
        md.contains("The board approved the plan on Monday."),
        "{md}"
    );
    assert!(md.contains("Owner    Alice  \nDue    Friday"), "{md}");
    assert!(!md.contains("OwnerAliceDueFriday"), "{md}");
    assert!(md.contains("Keep   gaps here."), "{md}");
    assert!(md.contains("Side callout."), "{md}");
    assert!(md.contains("END"), "{md}");
    assert!(md.contains("\\[1\\] Draft."), "{md}");
    assert!(md.contains("\\[2\\] Unaudited figures."), "{md}");
    assert!(!md.contains("Clause 4 is removed."), "{md}");
    assert!(!md.contains("Ann"), "{md}");
    assert!(!md.contains("Bob"), "{md}");
    assert!(!md.contains("Check with legal"), "{md}");

    // What the preview shows, not just the markdown handed to it: the
    // markers and the note text are both on screen.
    let shown = rendered(&md);
    assert!(
        shown.iter().any(|l| l == "Quarterly results[1]"),
        "{shown:?}"
    );
    assert!(
        shown
            .iter()
            .any(|l| l == "Revenue grew 12% in Q3[2] and margins held."),
        "{shown:?}"
    );
    assert!(shown.iter().any(|l| l == "[1] Draft."), "{shown:?}");
    assert!(
        shown.iter().any(|l| l == "[2] Unaudited figures."),
        "{shown:?}"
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
/// are staged under tar-archive extensions that `Editor::open` routes to
/// the archive browser before its text-size guard.
#[test]
fn staged_compressed_archive_stdin_routes_to_tar_browsers() {
    use crate::archive::{ArchiveKind, kind_from_ext};
    use crate::magic::Magic;

    let tmp = tempfile::tempdir().unwrap();
    let mut t = tar::Builder::new(Vec::new());
    let mut hdr = tar::Header::new_ustar();
    hdr.set_size(3);
    hdr.set_mode(0o600);
    hdr.set_cksum();
    t.append_data(&mut hdr, "a.txt", &b"hi\n"[..]).unwrap();
    let mut xz = Vec::new();
    lzma_rs::xz_compress(&mut std::io::Cursor::new(t.into_inner().unwrap()), &mut xz).unwrap();
    let p = stage_stdin(tmp.path(), &xz, None).unwrap();
    assert_eq!(
        kind_from_ext(&p),
        Some(ArchiveKind::TarXz),
        "{}",
        p.display()
    );
    let mut e = crate::widgets::editor::Editor::new();
    e.open(&p).unwrap();
    assert_eq!(e.archive.as_ref().expect("browsed").kind.label(), "TAR.XZ");

    for (magic, kind) in [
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
