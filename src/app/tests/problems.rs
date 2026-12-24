//! The Problems panel, project checks and markdown lint.

use super::*;

/// Negative hit-testing for PROBLEMS: on a narrow terminal the status bar's
/// diagnostics hit rect stops before the right cluster (`Ln 1, Col 1`), and
/// when the bottom panel is hidden a right-click where a PROBLEMS row sat
/// opens the editor's context menu instead of the hidden problem's.
#[test]
fn clicks_on_narrow_position_readout_or_hidden_panel_do_not_hit_problems() {
    use crate::lsp::manager::DiagnosticSeverity;
    use ratatui::{Terminal, backend::TestBackend};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // 56 cols: the right cluster (51 cells with its │ dividers) fits, but its
    // left edge still lands inside the diagnostics cluster, so the clip below
    // is exercised.
    let mut term = Terminal::new(TestBackend::new(56, 20)).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    let buf = term.backend().buffer();
    let row = buf.area.height - 1;
    let text: String = (0..buf.area.width)
        .map(|x| buf[(x, row)].symbol().chars().next().unwrap_or(' '))
        .collect();
    let ln_col =
        text.find("Ln ")
            .unwrap_or_else(|| panic!("no position readout in status row {text:?}")) as u16;
    let rx = ln_col.saturating_sub(1);
    assert!(
        app.status_hits.diagnostics.right() <= rx,
        "the diagnostics hit rect must stop where the right cluster starts \
         (rect {:?} reaches {}, cluster starts at {}); row reads {text:?}",
        app.status_hits.diagnostics,
        app.status_hits.diagnostics.right(),
        rx
    );
    let col_at = text.find("Col ").unwrap() as u16;
    assert!(
        !rect_contains(app.status_hits.diagnostics, col_at, row),
        "clicking the column readout opened PROBLEMS"
    );

    // Hidden bottom panel: right-click where a PROBLEMS row used to be opens
    // the editor's menu, not the hidden problem's.
    let file = tmp.path().join("hello.rs");
    let src: String = (0..60).map(|i| format!("fn f{i}() {{}}\n")).collect();
    std::fs::write(&file, &src).unwrap();
    app.editor.open_pinned(&file).unwrap();
    let by_server = std::collections::HashMap::from([(
        String::from("rustc"),
        vec![crate::lsp::manager::Diagnostic {
            start_line: 2,
            start_char: 3,
            end_line: 2,
            end_char: 6,
            severity: DiagnosticSeverity::Warning,
            message: String::from("function `f2` is never used"),
            tags: Default::default(),
            code: None,
            origin: None,
        }],
    )]);
    app.lsp.diagnostics.insert(file, by_server);
    app.rebuild_problems();
    app.bottom_panel_tab = BottomPanelTab::Problems;
    app.focus_pane(Pane::Editor);
    let _ = draw_buffer(&mut app, 140, 50);
    let list = app.problems.last_area;
    let (x, y) = (list.x + 30, list.y + 2);
    assert!(
        app.problems.diagnostic_at(y).is_some(),
        "a problem row is there"
    );
    app.show_terminal = false;
    let _ = draw_buffer(&mut app, 140, 50);
    assert!(
        rect_contains(app.editor.last_area, x, y),
        "the editor now covers the spot"
    );
    app.handle_mouse(mouse(
        crossterm::event::MouseEventKind::Down(crossterm::event::MouseButton::Right),
        x,
        y,
    ));
    let labels: Vec<String> = app
        .context_menu
        .as_ref()
        .map(|m| {
            menu_labels(&m.items)
                .into_iter()
                .map(String::from)
                .collect()
        })
        .unwrap_or_default();
    assert!(
        !labels
            .iter()
            .any(|l| l.contains("Navigator") && l.contains("Fix")),
        "the hidden problem's menu opened: {labels:?}"
    );
    assert!(
        labels.iter().any(|l| l.contains("Command Palette")),
        "the editor's menu opens there: {labels:?}"
    );
}

/// Built-in Markdown lint skips non-Markdown buffers, stays quiet on a clean
/// document until an edit introduces a violation, and produces editor
/// squiggles and MD025 diagnostics on a document with two H1 headings.
#[test]
fn sync_markdown_lint_tracks_edits_squiggles_and_skips_non_markdown() {
    let tmp = tempfile::tempdir().unwrap();
    let rs_file = tmp.path().join("a.rs");
    let clean_md = tmp.path().join("clean.md");
    let bad_md = tmp.path().join("a.md");
    std::fs::write(&rs_file, "#Not a heading, this is Rust\n").unwrap();
    std::fs::write(&clean_md, "# Title\n\nA clean paragraph.\n").unwrap();
    std::fs::write(&bad_md, "# Title\n\nBody.\n\n# Another\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&rs_file).unwrap();
    assert!(!app.sync_markdown_lint());
    assert!(app.merged_diagnostics(&rs_file).is_empty());

    app.editor.open_pinned(&clean_md).unwrap();
    assert!(!app.sync_markdown_lint());
    assert!(
        app.merged_diagnostics(&clean_md).is_empty(),
        "a clean document must not be flagged"
    );
    // Re-syncing an unchanged buffer must be a no-op (gated by edit_seq).
    assert!(!app.sync_markdown_lint());

    app.editor.goto_bottom();
    app.editor
        .insert_str_as("\n# Second Title\n", crate::provenance::Seat::Navigator);
    assert!(
        app.sync_markdown_lint(),
        "an edit that introduces a second H1 must re-lint and report a change"
    );
    assert!(
        app.merged_diagnostics(&clean_md)
            .iter()
            .any(|d| d.message.contains("MD025")),
        "the second H1 must be flagged after the edit"
    );

    app.editor.open_pinned(&bad_md).unwrap();
    assert!(
        app.sync_markdown_lint(),
        "a fresh markdown tab must lint on first sync"
    );
    assert_eq!(app.editor.diagnostics_path(), Some(bad_md.as_path()));
    assert!(
        app.editor
            .diagnostic_spans_for_test()
            .iter()
            .any(|line| !line.is_empty()),
        "MD025 should have produced at least one squiggle"
    );
    assert!(
        app.merged_diagnostics(&bad_md)
            .iter()
            .any(|d| d.message.contains("MD025"))
    );
}

/// Split-pane Markdown lint: settles when two panes hold different
/// `edit_seq`s, re-lints when focus moves between panes with the same
/// `edit_seq` but different text, and still lints (without retiring) a `.md`
/// held only by an inactive split group.
#[test]
fn sync_markdown_lint_handles_split_panes_equal_seq_and_inactive_groups() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("doc.md");
    std::fs::write(&file, "# Title\n\nplain\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&file).unwrap();
    app.split_editor();

    // Edit only the active (right) pane so the two panes have different seqs.
    app.editor.cursor_row = 2;
    app.editor.cursor_col = 0;
    for c in "#Bad".chars() {
        app.editor.insert_char(c);
    }
    let md018 = |app: &App| {
        app.merged_diagnostics(&file)
            .iter()
            .any(|d| d.message.contains("MD018"))
    };
    assert!(app.sync_markdown_lint(), "first lint stores diagnostics");
    assert!(md018(&app), "the edited pane has `#Bad`");
    assert!(
        !app.sync_markdown_lint(),
        "nothing changed since the last tick"
    );
    assert!(!app.sync_markdown_lint(), "and it stays settled");

    // Make an independent edit before the next sync (#1020). Ordinary
    // typing now mirrors, but divergent edits with matching counters are
    // still possible when two updates arrive between ticks.
    let seq_bad = app.editor.edit_seq;
    let left = app.editor_layout.inactive_groups_mut().next().unwrap();
    left.cursor_row = 2;
    left.cursor_col = 5;
    while left.edit_seq < seq_bad {
        left.insert_char('!');
    }
    app.focus_editor_group(true);
    assert_eq!(app.editor.edit_seq, seq_bad, "same seq, different text");
    assert!(!app.editor.lines.iter().any(|l| l.starts_with("#B")));

    // Switching focus to the clean pane with the same seq must re-lint.
    app.sync_markdown_lint();
    assert!(
        !md018(&app),
        "the clean pane has no MD018, so it must be re-linted"
    );

    // Close doc.md in the active (left) group so doc.md lives ONLY in the
    // inactive (right) group, which still holds `#Bad`.
    let other = tmp.path().join("other.txt");
    std::fs::write(&other, "plain\n").unwrap();
    app.editor.open_pinned(&other).unwrap();
    let md_idx = app
        .editor
        .iter_tabs()
        .position(|e| e.path.as_deref() == Some(file.as_path()))
        .expect("the active group still holds doc.md before the close");
    app.editor.close_tab(md_idx);
    assert!(
        !app.editor
            .iter_tabs()
            .any(|e| e.path.as_deref() == Some(file.as_path())),
        "doc.md must now live ONLY in the inactive group"
    );
    let held_inactive = app
        .editor_layout
        .inactive_groups()
        .flat_map(|g| g.editors.iter())
        .any(|e| e.path.as_deref() == Some(file.as_path()));
    assert!(held_inactive, "the inactive group holds doc.md");

    app.sync_markdown_lint();
    assert!(
        md018(&app),
        "a markdown tab in an inactive pane must still be linted"
    );
    app.sync_markdown_lint();
    assert!(
        md018(&app),
        "the tab is still open, so its diagnostics must survive the sweep"
    );
}

/// #851: for a file rumdl reports on, the built-in lint withdraws what it
/// published (rumdl reports the same rules, so each would show twice) and
/// stays quiet; a file rumdl does not report on (one only in a split's other
/// group, never sent to the servers) keeps it; and once rumdl stops
/// reporting on a file the lint runs on it again.
#[test]
fn sync_markdown_lint_stands_down_only_for_files_rumdl_reports_on() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a.md");
    let other = tmp.path().join("b.md");
    std::fs::write(&file, "# Title\n\nBody.\n\n# Another\n").unwrap();
    std::fs::write(&other, "# Title\n\nBody.\n\n# Another\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.editor.open_pinned(&other).unwrap();
    app.editor.open_pinned(&file).unwrap();
    let has_md025 = |app: &App, path: &std::path::Path| {
        app.merged_diagnostics(path)
            .iter()
            .any(|d| d.message.contains("MD025"))
    };
    assert!(app.sync_markdown_lint());
    assert!(has_md025(&app, &file), "the built-in lint reports MD025");
    assert!(has_md025(&app, &other));

    let lsp = || {
        app.lsp
            .manager
            .as_ref()
            .expect("a test App has an LSP manager")
    };
    lsp().set_document_servers_for_test(&file, &["marksman", "rumdl"]);
    lsp().set_document_servers_for_test(&other, &["marksman"]);
    assert!(app.sync_markdown_lint(), "standing down is a change");
    assert!(!has_md025(&app, &file), "withdrawn where rumdl reports");
    assert!(
        app.editor
            .diagnostic_spans_for_test()
            .iter()
            .all(|line| line.is_empty()),
        "and its squiggle is gone from the open tab"
    );
    assert!(has_md025(&app, &other), "kept where rumdl does not report");
    assert!(!app.sync_markdown_lint(), "and it stays quiet");

    // Retired from pulls, or crashed for good: rumdl leaves the file.
    app.lsp
        .manager
        .as_ref()
        .unwrap()
        .set_document_servers_for_test(&file, &["marksman"]);
    assert!(
        app.sync_markdown_lint(),
        "with rumdl gone the lint runs again"
    );
    assert!(has_md025(&app, &file));
}

/// #256, #296, #1522: PROBLEMS aggregates across files, excludes hints from
/// its list and counts (keeping them for editor hover/quick-fix) while
/// keeping information diagnostics, filters unopened files under OpenFiles
/// scope, refreshes when a file opens, and round-trips `ProblemScope` config
/// tokens.
#[test]
fn problems_panel_aggregates_filters_hints_and_respects_scope() {
    use crate::lsp::manager::{Diagnostic, DiagnosticSeverity, DiagnosticTags};
    use crate::widgets::problems::ProblemScope;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    // Aggregation across files + #1522 hint exclusion vs information inclusion.
    let a = tmp.path().join("a.ts");
    let b = tmp.path().join("b.rs");
    let hints = tmp.path().join("hints.py");
    let info = tmp.path().join("info.py");
    let unused = DiagnosticTags {
        unnecessary: true,
        deprecated: false,
    };
    app.lsp.diagnostics.insert(
        a.clone(),
        std::collections::HashMap::from([(
            String::from("vtsls"),
            vec![
                diag(0, 1, DiagnosticSeverity::Error),
                Diagnostic {
                    tags: unused,
                    ..diag(2, 5, DiagnosticSeverity::Hint)
                },
                diag(6, 9, DiagnosticSeverity::Hint),
                diag(10, 12, DiagnosticSeverity::Warning),
            ],
        )]),
    );
    app.lsp.diagnostics.insert(
        b.clone(),
        std::collections::HashMap::from([(
            String::from("rustc"),
            vec![diag(0, 1, DiagnosticSeverity::Error)],
        )]),
    );
    app.lsp.diagnostics.insert(
        hints.clone(),
        std::collections::HashMap::from([(
            String::from("ty"),
            vec![
                diag(0, 3, DiagnosticSeverity::Hint),
                diag(4, 7, DiagnosticSeverity::Hint),
            ],
        )]),
    );
    app.lsp.diagnostics.insert(
        info.clone(),
        std::collections::HashMap::from([(
            String::from("ty"),
            vec![diag(0, 3, DiagnosticSeverity::Information)],
        )]),
    );

    app.rebuild_problems();
    assert_eq!(app.problems.total_count(), 4);
    assert_eq!(app.problems.error_count(), 2);
    assert_eq!(app.problems.warning_count(), 1);
    let paths: Vec<&std::path::PathBuf> = app.problems.groups().iter().map(|g| &g.path).collect();
    assert_eq!(paths.len(), 3, "hints-only file has no PROBLEMS group");
    assert!(!paths.contains(&&hints));
    assert!(paths.contains(&&a) && paths.contains(&&b) && paths.contains(&&info));
    let a_sevs: Vec<DiagnosticSeverity> = app
        .problems
        .groups()
        .iter()
        .find(|g| g.path == a)
        .unwrap()
        .items
        .iter()
        .map(|i| i.severity)
        .collect();
    assert_eq!(
        a_sevs,
        [DiagnosticSeverity::Error, DiagnosticSeverity::Warning]
    );
    assert_eq!(
        app.merged_diagnostics(&a).len(),
        4,
        "the editor still gets every hint, for its hover and Ctrl+."
    );

    // #256 & #296: WholeProject shows unopened files, OpenFiles filters them
    // and refreshes when a file opens without a new diagnostic push.
    app.lsp.diagnostics.clear();
    let opened = tmp.path().join("opened.rs");
    let never = tmp.path().join("never_opened.rs");
    let later = tmp.path().join("later.rs");
    for f in [&opened, &never, &later] {
        std::fs::write(f, "fn f() {}\n").unwrap();
    }
    app.editor.open_pinned(&opened).unwrap();
    for p in [&opened, &never] {
        app.lsp.diagnostics.insert(
            p.clone(),
            std::collections::HashMap::from([(
                String::from("rust-analyzer"),
                vec![diag(0, 4, DiagnosticSeverity::Error)],
            )]),
        );
    }
    app.problems.scope = ProblemScope::WholeProject;
    app.rebuild_problems();
    assert_eq!(
        app.problems.groups().len(),
        2,
        "whole project lists the unopened file too"
    );
    assert!(app.problems.groups().iter().any(|g| g.path == never));
    let whole_count = app.problems.total_count();

    app.problems.scope = ProblemScope::OpenFiles;
    app.rebuild_problems();
    let scoped_paths: Vec<&std::path::PathBuf> =
        app.problems.groups().iter().map(|g| &g.path).collect();
    assert_eq!(scoped_paths, [&opened], "open files drops the unopened one");
    assert!(
        app.problems.total_count() < whole_count,
        "the badge counts the same filtered list"
    );

    app.lsp.diagnostics.insert(
        later.clone(),
        std::collections::HashMap::from([(
            String::from("rust-analyzer"),
            vec![diag(0, 4, DiagnosticSeverity::Error)],
        )]),
    );
    app.rebuild_problems();
    assert!(
        !app.problems.groups().iter().any(|g| g.path == later),
        "not open yet, so Open Files scope hides it"
    );
    app.editor.open_pinned(&later).unwrap();
    app.sync_lsp();
    assert!(
        app.problems.groups().iter().any(|g| g.path == later),
        "opening the file refreshes the scoped panel"
    );

    // ProblemScope config tokens round-trip, accept the palette label, and
    // default unrecognised values to WholeProject.
    for scope in [ProblemScope::OpenFiles, ProblemScope::WholeProject] {
        assert_eq!(
            ProblemScope::from_config(scope.to_config()),
            scope,
            "{} must survive a save/load cycle",
            scope.to_config()
        );
    }
    assert_eq!(
        ProblemScope::from_config("Open Files"),
        ProblemScope::OpenFiles
    );
    assert_eq!(
        ProblemScope::from_config("nonsense"),
        ProblemScope::WholeProject
    );
}

/// #1104: hovering a PROBLEMS row returns its full message/source/location as a
/// tooltip, and right-clicking offers Copy and Copy Message alongside Fix with
/// Navigator.
#[test]
fn problems_row_hover_tooltip_and_copy_context_menu_expose_full_message() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("src/main.ts");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "const admin = { mail: 'a@b' };\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let msg = "Object literal may only specify known properties, but 'mail' does not exist in type 'User'. Did you mean to write 'email'?";
    let mut by_server = std::collections::HashMap::new();
    by_server.insert(
        String::from("tsc"),
        vec![crate::lsp::manager::Diagnostic {
            start_line: 0,
            start_char: 16,
            end_line: 0,
            end_char: 20,
            severity: crate::lsp::manager::DiagnosticSeverity::Error,
            message: msg.to_string(),
            tags: Default::default(),
            code: Some(crate::lsp::manager::DiagnosticCode {
                value: String::from("TS2561"),
                source: Some(String::from("tsc")),
                href: None,
            }),
            origin: None,
        }],
    );
    app.lsp.diagnostics.insert(file.clone(), by_server);
    app.rebuild_problems();
    app.bottom_panel_tab = BottomPanelTab::Problems;

    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 24)).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    let area = app.problems.last_area;
    let diag_row = (area.y..area.y + area.height)
        .find(|&r| app.problems.diagnostic_at(r).is_some())
        .expect("a diagnostic row painted in PROBLEMS");

    // Hovering the diagnostic row exposes the full message, source/code, and location.
    let tip = app
        .ui_tooltip_text_at(area.x + 2, diag_row)
        .expect("hovering a PROBLEMS row yields a tooltip");
    assert!(tip.contains(msg), "full message in tooltip: {tip}");
    assert!(tip.contains("TS2561"), "code in tooltip: {tip}");
    assert!(
        tip.contains("src/main.ts:1:17"),
        "location in tooltip: {tip}"
    );

    // Right-click menu offers Copy, Copy Message, and Fix with Navigator.
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Right),
        column: area.x + 2,
        row: diag_row,
        modifiers: KeyModifiers::NONE,
    });
    let labels: Vec<String> = app
        .context_menu
        .as_ref()
        .expect("menu open")
        .items
        .iter()
        .filter_map(|e| match e {
            MenuEntry::Item { label, .. } => Some(label.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(labels, vec!["Copy", "Copy Message", "Fix with Navigator"]);

    // Executing Copy copies `file:line:col: severity: message [source]`.
    let copy_action = app.context_menu.as_ref().unwrap().items[0]
        .action()
        .expect("Copy action")
        .clone();
    let copy_msg_action = app.context_menu.as_ref().unwrap().items[1]
        .action()
        .expect("Copy Message action")
        .clone();
    app.dispatch_menu_action(copy_action, tmp.path().to_path_buf());
    assert_eq!(
        crate::clipboard::last_copy().as_deref(),
        Some(
            "src/main.ts:1:17: error: Object literal may only specify known properties, but 'mail' does not exist in type 'User'. Did you mean to write 'email'? [tsc(TS2561)]"
        )
    );
    app.dispatch_menu_action(copy_msg_action, tmp.path().to_path_buf());
    assert_eq!(crate::clipboard::last_copy().as_deref(), Some(msg));
}

/// #1104 review: a long Problems tooltip stays open when the pointer enters it
/// so the wheel can scroll past its height cap, and scrolling or replacing
/// diagnostics under a resting pointer dismisses the stale tooltip.
#[test]
fn problems_tooltip_scrolls_and_revalidates_on_scroll_and_updates() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("src/long.ts");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "const x = 1;\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let long_msg = (1..=30)
        .map(|i| format!("detail line {i} explaining the exact type mismatch"))
        .collect::<Vec<_>>()
        .join("\n");
    let make_diag = |line: u32, message: String| crate::lsp::manager::Diagnostic {
        start_line: line,
        start_char: 0,
        end_line: line,
        end_char: 5,
        severity: crate::lsp::manager::DiagnosticSeverity::Error,
        message,
        tags: Default::default(),
        code: None,
        origin: None,
    };
    let mut by_server = std::collections::HashMap::new();
    let mut diags = vec![make_diag(0, long_msg.clone())];
    for i in 1..15u32 {
        diags.push(make_diag(i, format!("other error #{i}")));
    }
    by_server.insert(String::from("tsc"), diags);
    app.lsp.diagnostics.insert(file.clone(), by_server);
    app.rebuild_problems();
    app.bottom_panel_tab = BottomPanelTab::Problems;

    let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(90, 24)).unwrap();
    term.draw(|f| app.render(f)).unwrap();

    let area = app.problems.last_area;
    let diag_row = (area.y..area.y + area.height)
        .find(|&r| app.problems.diagnostic_at(r).is_some())
        .expect("a diagnostic row painted in PROBLEMS");

    // Hover the first diagnostic row and open its tooltip.
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: area.x + 2,
        row: diag_row,
        modifiers: KeyModifiers::NONE,
    });
    app.ui_tooltip = Some(crate::widgets::hover_popup::HoverPopup::new_compact(
        app.ui_tooltip_label.as_deref().unwrap().to_string(),
        (area.x + 2, diag_row),
    ));
    app.poll_ui_tooltip(); // sync initial problems_hint_view
    term.draw(|f| app.render(f)).unwrap();

    // Moving onto the tooltip keeps it open and wheel scrolling advances it.
    let tip_area = app.ui_tooltip.as_ref().unwrap().last_area;
    assert!(tip_area.width > 0 && tip_area.height > 0);
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: tip_area.x + 1,
        row: tip_area.y + 1,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        app.ui_tooltip.is_some(),
        "moving onto a long diagnostic tooltip must keep it open"
    );
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::ScrollDown,
        column: tip_area.x + 1,
        row: tip_area.y + 1,
        modifiers: KeyModifiers::NONE,
    });
    assert!(
        app.ui_tooltip.as_ref().unwrap().scroll > 0,
        "wheel ScrollDown over the tooltip must scroll its hidden lines"
    );

    // Move back to the diagnostic row and scroll the Problems list underneath it:
    // the stale tooltip must be dismissed and label updated to the new row.
    app.handle_mouse(MouseEvent {
        kind: MouseEventKind::Moved,
        column: area.x + 2,
        row: diag_row,
        modifiers: KeyModifiers::NONE,
    });
    app.ui_tooltip = Some(crate::widgets::hover_popup::HoverPopup::new_compact(
        app.ui_tooltip_label.as_deref().unwrap().to_string(),
        (area.x + 2, diag_row),
    ));
    app.poll_ui_tooltip();
    app.problems.scroll_down(2);
    assert!(
        app.poll_ui_tooltip(),
        "scrolling Problems under a resting pointer must dismiss the stale tooltip"
    );
    assert!(app.ui_tooltip.is_none());
    assert!(
        app.ui_tooltip_label
            .as_deref()
            .is_some_and(|s| s.contains("other error #")),
        "resting pointer re-arms on the row now under it: {:?}",
        app.ui_tooltip_label
    );

    // Replacing/clearing diagnostics via LSP update also dismisses an open tooltip.
    app.ui_tooltip = Some(crate::widgets::hover_popup::HoverPopup::new_compact(
        app.ui_tooltip_label.as_deref().unwrap().to_string(),
        (area.x + 2, diag_row),
    ));
    app.lsp.diagnostics.clear();
    app.rebuild_problems();
    assert!(
        app.poll_ui_tooltip(),
        "clearing diagnostics must dismiss the stale tooltip"
    );
    assert!(app.ui_tooltip.is_none());
    assert!(app.ui_tooltip_label.is_none());
}

/// #212, #1523: clicking PROBLEMS / TERMINAL tabs switches views, clicking a
/// diagnostic row or its related-location row jumps to the file and converted
/// UTF-16 column, and typing in the focused panel filters with Backspace/Esc
/// clearing before leaving focus.
#[test]
fn problems_panel_tabs_clicks_related_locations_and_keyboard_filter() {
    use crate::lsp::manager::{Diagnostic, DiagnosticSeverity};
    let tmp = tempfile::tempdir().unwrap();
    let main = tmp.path().join("src/main.rs");
    let lib = tmp.path().join("src/lib.rs");
    std::fs::create_dir_all(tmp.path().join("src")).unwrap();
    std::fs::write(&main, "fn a() {}\nfn b() {}\nfn run() {}\n").unwrap();
    std::fs::write(&lib, "fn a() {}\nlet s = \"😀\"; let first = &v[0];\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();

    let wire = lsp_types::Diagnostic {
        range: lsp_types::Range::new(
            lsp_types::Position::new(2, 3),
            lsp_types::Position::new(2, 6),
        ),
        severity: Some(lsp_types::DiagnosticSeverity::WARNING),
        message: "cannot borrow `v` as mutable".into(),
        related_information: Some(vec![lsp_types::DiagnosticRelatedInformation {
            location: lsp_types::Location {
                uri: lsp_types::Url::from_file_path(&lib).unwrap(),
                range: lsp_types::Range::new(
                    lsp_types::Position::new(1, 27),
                    lsp_types::Position::new(1, 28),
                ),
            },
            message: "immutable borrow occurs here".into(),
        }]),
        ..Default::default()
    };
    let related_diag = crate::lsp::client::convert_diagnostic("rust-analyzer", &wire);
    let by_server = std::collections::HashMap::from([(
        String::from("rust-analyzer"),
        vec![
            Diagnostic {
                start_line: 0,
                start_char: 0,
                end_line: 0,
                end_char: 1,
                severity: DiagnosticSeverity::Error,
                message: String::from("mismatched types"),
                tags: Default::default(),
                code: None,
                origin: None,
            },
            related_diag,
        ],
    )]);
    app.lsp.diagnostics.insert(main.clone(), by_server);
    app.rebuild_problems();
    assert_eq!(
        app.problems.groups()[0].items[1].related[0].rel_path,
        "src/lib.rs"
    );

    let backend = ratatui::backend::TestBackend::new(140, 50);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Terminal);
    let r = app.panel_hits.problems_tab;
    assert!(r.width > 0, "the PROBLEMS tab must have a hit rect");
    left_click(&mut app, r.x, r.y);
    assert_eq!(
        app.bottom_panel_tab,
        BottomPanelTab::Problems,
        "a click on the PROBLEMS tab activates that view"
    );

    // Re-draw so PROBLEMS lays out its rows: 0 toolbar, 1 file, 2 line-0 diag,
    // 3 line-2 diag, 4 related location.
    term.draw(|f| app.render(f)).unwrap();
    let list = app.problems.last_area;
    left_click(&mut app, list.x + 4, list.y + 3);
    assert_eq!(
        app.editor.path.as_deref(),
        Some(main.as_path()),
        "clicking the row opens the file"
    );
    assert_eq!(app.editor.cursor_row, 2, "and jumps to the diagnostic line");

    left_click(&mut app, list.x + 10, list.y + 4);
    assert_eq!(app.editor.path.as_deref(), Some(lib.as_path()));
    assert_eq!(
        (app.editor.cursor_row, app.editor.cursor_col),
        (1, 26),
        "on the `v` the borrow takes (UTF-16 emoji col converted)"
    );

    // #212: typing filters, Backspace pops, first Esc clears filter while
    // keeping focus, second Esc returns focus to Editor.
    app.focus_pane(Pane::Terminal);
    for c in "mismatch".chars() {
        app.handle_key(key(KeyCode::Char(c), KeyModifiers::NONE))
            .unwrap();
    }
    assert_eq!(
        app.problems.text_filter, "mismatch",
        "plain typing must reach the panel's filter"
    );
    app.handle_key(key(KeyCode::Backspace, KeyModifiers::NONE))
        .unwrap();
    assert_eq!(app.problems.text_filter, "mismatc", "Backspace pops");
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.problems.text_filter.is_empty(), "Esc clears the filter");
    assert!(
        app.focus == Pane::Terminal,
        "the first Esc only clears; the pane keeps focus"
    );
    app.handle_key(key(KeyCode::Esc, KeyModifiers::NONE))
        .unwrap();
    assert!(app.focus == Pane::Editor, "the second Esc leaves the panel");

    // And the TERMINAL tab switches back.
    let t = app.panel_hits.terminal_tab;
    left_click(&mut app, t.x, t.y);
    assert_eq!(app.bottom_panel_tab, BottomPanelTab::Terminal);
}

/// The PROBLEMS count badge paints as a tinted cap-free chip on Croft Loch
/// and an orange Powerline-capped pill on Croft Black, and going to zero
/// requests no image clear when no badge image was ever drawn.
#[test]
fn problems_count_badge_paints_per_theme_and_skips_clear_when_undrawn() {
    use crate::lsp::manager::DiagnosticSeverity;
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let t = crate::theme::tones(app.theme).expect("Croft Loch is the default");
    let a = tmp.path().join("a.rs");
    app.lsp.diagnostics.insert(
        a,
        std::collections::HashMap::from([(
            String::from("rustc"),
            vec![diag(0, 1, DiagnosticSeverity::Error)],
        )]),
    );
    app.rebuild_problems();
    let backend = ratatui::backend::TestBackend::new(140, 50);
    let mut term = ratatui::Terminal::new(backend).unwrap();

    // Croft Loch: tinted red chip, no Powerline caps, no brand orange.
    term.draw(|f| app.render(f)).unwrap();
    let orange = crate::gradient::rgb_color(crate::gradient::GRAD_TR);
    {
        let buf = term.backend().buffer();
        let tab = app.panel_hits.problems_tab;
        let cells: Vec<_> = (tab.x..tab.right()).map(|x| &buf[(x, tab.y)]).collect();
        let text: String = cells.iter().map(|c| c.symbol()).collect();
        assert!(text.ends_with(" 1 "), "{text:?}");
        assert!(
            cells
                .iter()
                .all(|c| !matches!(c.symbol(), "\u{e0b6}" | "\u{e0b4}") && c.bg != orange),
            "no Powerline caps, no orange: {text:?}"
        );
        let digit = cells[cells.len() - 2];
        let red = (0xe5, 0x53, 0x4b);
        let fill = crate::gradient::rgb_color(crate::gradient::lerp_rgb(t.chrome, red, 0.22));
        assert_eq!(digit.bg, fill, "the chip is red laid into the chrome");
        assert_eq!(cells[cells.len() - 1].bg, fill, "padded both sides");
        assert_ne!(digit.fg, digit.bg);
    }

    // Croft Black: orange pill with rounded Powerline right cap.
    app.apply_theme(crate::theme::Theme::BLACK);
    term.draw(|f| app.render(f)).unwrap();
    {
        let buf = term.backend().buffer();
        let strip = app.panel_hits.problems_tab;
        let painted = (strip.x..strip.x + strip.width).any(|x| buf[(x, strip.y)].bg == orange);
        assert!(painted, "the problem count wears an orange pill");
        let cap_r = (strip.x..strip.x + strip.width)
            .any(|x| buf[(x, strip.y)].symbol() == "\u{e0b4}" && buf[(x, strip.y)].fg == orange);
        assert!(cap_r, "the pill has a rounded orange right cap");
    }

    // Zero count clears nothing when no inline badge image was ever drawn.
    app.lsp.diagnostics.clear();
    app.rebuild_problems();
    app.overlays
        .activity
        .set_images(super::ActivityBarImages::default());
    app.problems_badge_count = usize::MAX;
    app.refresh_problems_badge();
    assert!(!app.consume_problems_badge_image_clear());
}

/// #1594: build scans install and replace diagnostics per pane, clear them,
/// filter built-in `go`/`lint`/`no-column` rows to existing files, and honor
/// custom `matchers.json` rules (`severity_map`, `applies_to`, and keeping
/// missing-file rows even when named `go`).
#[test]
fn build_scan_builtin_and_custom_matchers_per_pane_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let cwd = tmp.path().join("proj");
    std::fs::create_dir(&cwd).unwrap();

    let cargo_out = "error[E0308]: mismatched types\n  --> src/main.rs:12:5\n";
    assert!(app.apply_build_scan(0, Some(&cwd), "cargo build", cargo_out));
    let expected = cwd.join("src/main.rs");
    let groups = app.problems.groups().to_vec();
    let g = groups
        .iter()
        .find(|g| g.path == expected)
        .expect("the resolved file must group in PROBLEMS");
    assert_eq!(g.items.len(), 1);
    assert_eq!(g.items[0].source, "rustc");
    assert_eq!((g.items[0].line, g.items[0].col), (11, 4));

    // A second pane contributes a different file; both coexist.
    assert!(app.apply_build_scan(1, Some(&cwd), "make", "main.c:7:3: error: boom\n"));
    assert_eq!(app.problems.groups().len(), 2);

    // Pane 0 rebuilds clean: its contribution clears, pane 1's stays.
    assert!(app.apply_build_scan(0, Some(&cwd), "cargo build", "   Finished dev profile\n"));
    let groups = app.problems.groups().to_vec();
    assert_eq!(groups.len(), 1, "pane 0's fixed errors must vanish");
    assert!(groups[0].path.ends_with("main.c"));

    // Clean output from a pane with no history is a no-op.
    assert!(!app.apply_build_scan(5, Some(&cwd), "true", "all good\n"));

    app.clear_build_diagnostics();
    assert!(app.problems.groups().is_empty());
    assert!(app.status.contains("Cleared 1 build diagnostic"));

    // #1594: built-in go/lint/no-column rows reach PROBLEMS only for real files.
    std::fs::write(tmp.path().join("main.go"), "package main\n").unwrap();
    std::fs::write(tmp.path().join("app.py"), "import os\n").unwrap();
    let out = "./main.go:4:6: declared and not used: unused\n\
               app.py:1:1: F401 'os' imported but unused\n\
               notes.go:9:9: just some text\n\
               ghost.py:3:1: E999 not a real file\n\
               app.py:2: error: Incompatible types in assignment\n";
    assert!(app.apply_build_scan(3, Some(tmp.path()), "go build ./... ; flake8 app.py", out));
    let mut rows: Vec<(String, u32, String)> = app
        .problems
        .groups()
        .iter()
        .flat_map(|g| {
            let name = g.path.file_name().unwrap().to_string_lossy().into_owned();
            g.items
                .iter()
                .map(move |i| (name.clone(), i.line, i.source.clone()))
        })
        .collect();
    rows.sort();
    assert_eq!(
        rows,
        [
            (String::from("app.py"), 0, String::from("lint")),
            (String::from("app.py"), 1, String::from("no-column")),
            (String::from("main.go"), 3, String::from("go")),
        ]
    );
    app.clear_build_diagnostics();

    // Custom matchers from matchers.json: severity_map, applies_to glob, and
    // a custom matcher named `go` keeps rows for missing files (#1594).
    app.matchers = std::sync::Arc::new(crate::problem_matchers::MatcherSet::from_json(
        r##"[
          { "name": "mylint",
            "pattern": "^(?P<file>\\S+):(?P<line>\\d+):(?P<col>\\d+) (?P<severity>\\w+) (?P<message>.+)$",
            "severity_map": { "E": "error" },
            "applies_to": "mylint*" },
          { "name": "go",
            "pattern": "^(?P<file>\\S+):(?P<line>\\d+):(?P<col>\\d+) (?P<severity>\\w+) (?P<message>.+)$",
            "applies_to": "mygo*" }
        ]"##,
    ));
    let mylint_out = "src/a.py:12:5 E undefined name 'x'\n";
    assert!(app.apply_build_scan(0, Some(&cwd), "mylint src/", mylint_out));
    let groups = app.problems.groups().to_vec();
    let g = groups
        .iter()
        .find(|g| g.path == cwd.join("src/a.py"))
        .expect("the custom matcher's file must group in PROBLEMS");
    assert_eq!(g.items.len(), 1);
    assert_eq!(g.items[0].source, "mylint");
    assert_eq!(
        g.items[0].severity,
        crate::lsp::manager::DiagnosticSeverity::Error,
        "severity_map turns E into an error"
    );
    assert_eq!((g.items[0].line, g.items[0].col), (11, 4));
    // The applies_to glob keeps the matcher off other commands: the same
    // output under `cargo build` matches nothing in a fresh pane, and leaves
    // pane 0's `mylint` rows intact until `mylint` itself reruns clean (#948).
    assert!(!app.apply_build_scan(1, Some(&cwd), "cargo build", mylint_out));
    assert!(!app.apply_build_scan(0, Some(&cwd), "cargo build", mylint_out));
    assert_eq!(
        app.problems.groups().len(),
        1,
        "unrelated command keeps mylint rows"
    );
    assert!(app.apply_build_scan(0, Some(&cwd), "mylint src/", "ok\n"));
    assert!(
        app.problems.groups().is_empty(),
        "clean rerun clears mylint rows"
    );

    let missing_go = "gen/missing.go:3:1 error generated file absent\n";
    assert!(app.apply_build_scan(0, Some(tmp.path()), "mygo build", missing_go));
    let groups = app.problems.groups().to_vec();
    let g = groups
        .iter()
        .find(|g| g.path == tmp.path().join("gen/missing.go"))
        .expect("a user matcher's row must not need an existing file");
    assert_eq!(g.items[0].source, "go");
}

/// #1106: the same caret target for a task, a terminal command and an
/// unopened TypeScript file. The row and F8 both use character offsets.
#[test]
fn build_rows_jump_to_the_token_after_multibyte_wide_and_astral_text() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let code = "int main(void) { const char *s = \"日本語\"; int x = \"a\"; return x; }\n";
    let ts = "const s = \"🎉🎉\"; const k: number = \"x\";\n";
    std::fs::write(root.join("m.c"), code).unwrap();
    std::fs::write(root.join("e.ts"), ts).unwrap();

    for (command, output, file, col, token) in [
        (
            "clang -fsyntax-only m.c",
            "m.c:1:51: error: int conversion",
            "m.c",
            45,
            'x',
        ),
        (
            "gcc -fsyntax-only m.c",
            "m.c:1:52: warning: int conversion",
            "m.c",
            49,
            '"',
        ),
        ("tsc", "e.ts(1,25): error TS2322: mismatch", "e.ts", 23, 'k'),
        (
            "eslint",
            "e.ts:1:25: bad variable [Error/test]",
            "e.ts",
            23,
            'k',
        ),
    ] {
        let mut app = App::new(root.to_path_buf()).unwrap();
        if command.starts_with("clang") {
            let matcher = crate::problem_matchers::well_known("$gcc").unwrap();
            app.assign_task_matcher(1, Some(std::sync::Arc::new(matcher)));
        }
        assert!(app.apply_build_scan(1, Some(root), command, output));
        let row = &app.problems.groups()[0].items[0];
        assert_eq!(row.col + 1, col, "{command}");
        assert!(!row.col_utf16);
        app.handle_key(key(KeyCode::F(8), KeyModifiers::NONE))
            .unwrap();
        assert_eq!(app.editor.path.as_ref(), Some(&root.join(file)));
        assert_eq!(app.editor.cursor_col + 1, col as usize, "{command}");
        let source = if file == "m.c" { code } else { ts };
        assert_eq!(source.chars().nth(app.editor.cursor_col), Some(token));
    }
}

#[test]
fn unresolved_typescript_offsets_are_converted_when_the_file_opens() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut app = App::new(root.to_path_buf()).unwrap();
    app.apply_build_scan(1, Some(root), "tsc", "late.ts(1,5): error TS2322: type");
    assert!(app.problems.groups()[0].items[0].col_utf16);
    std::fs::write(root.join("late.ts"), "🎉🎉x\n").unwrap();
    app.go_to_problem(true, false);
    assert_eq!(app.editor.cursor_col, 2);
}

/// #1488: watch-task batches convert display columns on tabbed lines, and a
/// build run after a screen-clearing watcher exits still reaches PROBLEMS
/// instead of being swallowed by a stale one-shot skip.
#[test]
fn watch_build_diags_convert_columns_and_recover_after_watcher_exit() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("t.c"), "{\n\t\t\tint u;\n}\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let row = crate::build_matchers::BuildDiag {
        file: String::from("t.c"),
        line: 1,
        // Three tabs at stop 8 put `u` on display column 28.
        col: 28,
        severity: crate::lsp::manager::DiagnosticSeverity::Warning,
        message: String::from("unused"),
        column_unit: None,
        source: String::from("build"),
        needs_file: false,
    };
    app.install_build_diags(
        7,
        Some(tmp.path()),
        vec![row],
        crate::build_matchers::DEFAULT_TABSTOP,
    );
    let rows = &app.build_diagnostics[&tmp.path().join("t.c")];
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].1.col, 7, "display column 28 is the `u`, char 7");
    app.clear_build_diagnostics();

    // #1488: watcher publishes mid-run, exits on Ctrl+C with erased output,
    // and the next build in the same pane must be scanned.
    let pane = app.run_project_task(long_task("tsc --watch")).unwrap();
    let cwd = tmp.path().to_path_buf();
    let stale = "main.ts(1,7): error TS2322: Type 'string' is not assignable to type 'number'.\n";
    let fresh = "main.ts(2,7): error TS2322: Type 'number' is not assignable to type 'string'.\n";
    assert!(app.apply_build_scan(pane, Some(&cwd), "tsc --watch", stale));
    app.watch_published_panes.insert(pane);
    finish_pane_command(&mut app, pane, Some(130), 5_000);
    assert!(
        app.apply_build_scan(pane, Some(&cwd), "tsc", fresh),
        "the build after the watcher is scanned"
    );
    let groups = app.problems.groups().to_vec();
    assert_eq!(groups.len(), 1, "{groups:?}");
    let lines: Vec<u32> = groups[0].items.iter().map(|d| d.line).collect();
    assert_eq!(
        lines,
        [1],
        "the build's line 2 error (0-based 1), not the watcher's line 1"
    );
}

/// #256, #532: whole-project checks report unopened files, replace prior
/// sweep findings on rerun, coexist with pane builds, and each producer
/// clears only its own rows on a shared file.
#[test]
fn project_check_reports_unopened_files_replaces_on_rerun_and_isolates_producers() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.ts");
    let b = tmp.path().join("b.ts");
    let c = tmp.path().join("c.ts");
    let shared = tmp.path().join("shared.ts");
    std::fs::write(&a, "export const x: string = 1;\n").unwrap();
    std::fs::write(&b, "export const y: string = 2;\n").unwrap();
    std::fs::write(&c, "export const z = 3;\n").unwrap();
    std::fs::write(&shared, "export const s = 1;\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    assert!(app.editor.path.is_none(), "no file is open");

    app.ingest_project_check(
        None,
        "a.ts(1,14): error TS2322: Type 'number' is not assignable to type 'string'.\n\
         b.ts(1,14): error TS2322: Type 'number' is not assignable to type 'string'.\n",
    );
    app.rebuild_problems();
    let paths = |app: &App| -> Vec<std::path::PathBuf> {
        app.problems
            .groups()
            .iter()
            .map(|g| g.path.clone())
            .collect()
    };
    let p = paths(&app);
    assert!(
        p.contains(&a) && p.contains(&b),
        "both unopened files must reach PROBLEMS, got {p:?}"
    );

    // Re-running replaces the previous sweep: fixed b.ts vanishes.
    app.ingest_project_check(
        None,
        "a.ts(1,14): error TS2322: Type 'number' is not assignable to type 'string'.\n",
    );
    app.rebuild_problems();
    let p = paths(&app);
    assert!(p.contains(&a) && !p.contains(&b), "got {p:?}");

    // Pane 1 build output coexists with the sweep.
    app.apply_build_scan(
        1,
        Some(tmp.path()),
        "tsc",
        "c.ts(1,1): error TS1005: ';' expected.\n",
    );
    app.rebuild_problems();
    let p = paths(&app);
    assert!(
        p.contains(&a) && p.contains(&c),
        "a pane's build output and the project sweep coexist, got {p:?}"
    );

    // #532: shared file reported by both pane 1 and sweep; each clears only its own.
    let line = |code: &str| format!("shared.ts(1,1): error {code}: boom.\n");
    app.apply_build_scan(1, Some(tmp.path()), "tsc", &line("TS1001"));
    app.ingest_project_check(Some(tmp.path()), &line("TS2002"));
    app.rebuild_problems();
    let shared_rows = |app: &App| -> Vec<String> {
        app.problems
            .groups()
            .iter()
            .filter(|g| g.path == shared)
            .flat_map(|g| g.items.iter().map(|i| i.message.clone()))
            .collect()
    };
    assert_eq!(shared_rows(&app).len(), 2, "{:?}", shared_rows(&app));

    app.ingest_project_check(Some(tmp.path()), "");
    app.rebuild_problems();
    let after = shared_rows(&app);
    assert_eq!(after.len(), 1, "sweep row goes, pane row stays: {after:?}");
    assert!(
        after[0].contains("TS1001"),
        "surviving row is the pane's: {after:?}"
    );

    app.apply_build_scan(1, Some(tmp.path()), "tsc", "");
    app.rebuild_problems();
    assert!(
        shared_rows(&app).is_empty(),
        "with both producers clean the file has no rows: {:?}",
        shared_rows(&app)
    );
}

/// #256, #532: whole-project check status distinguishes checker invocation
/// failures (including ANSI banners on stdout) from genuinely clean runs,
/// never double-counts files shared with a pane in either ordering, and
/// counts only its own findings even alongside LSP errors or OpenFiles scope.
#[cfg(unix)]
#[test]
fn project_check_status_handles_failures_clean_runs_and_producer_isolation() {
    use crate::lsp::manager::DiagnosticSeverity;
    let tmp = tempfile::tempdir().unwrap();
    let shared = tmp.path().join("shared.ts");
    let only = tmp.path().join("only.ts");
    let other = tmp.path().join("other.rs");
    std::fs::write(&shared, "export const a = 1;\n").unwrap();
    std::fs::write(&only, "export const b = 2;\n").unwrap();
    std::fs::write(&other, "fn main() {}\n").unwrap();

    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    // Invocation failure: non-zero exit, output no matcher claims.
    app.finish_project_check_for_test(
        tmp.path(),
        "error TS5023: Unknown compiler option '--nosuchflag'.\n",
        "",
        false,
    );
    assert!(
        app.status.contains("failed")
            && !app.status.contains("no problems")
            && app.status.contains("TS5023"),
        "{:?}",
        app.status
    );
    // ANSI banner after blank line on stdout strips escapes and names reason.
    app.finish_project_check_for_test(
        tmp.path(),
        "\n\x1b[41m\x1b[37m This is not the tsc command you are looking for \x1b[0m\n",
        "",
        false,
    );
    assert!(
        app.status.contains("not the tsc command")
            && !app.status.contains('\u{1b}')
            && app.status != "The project checker failed: ",
        "{:?}",
        app.status
    );
    // Genuine clean run: zero rows and zero exit.
    app.finish_project_check_for_test(tmp.path(), "", "", true);
    assert_eq!(app.status, "Whole-project check: no problems");

    // Both producer orderings on a shared file avoid double-counting.
    let line = |f: &str| format!("{f}(1,1): error TS2322: Type error.\n");
    app.finish_project_check_for_test(tmp.path(), &line("shared.ts"), "", false);
    assert_eq!(app.status, "Whole-project check: 1 problem");
    app.apply_build_scan(1, Some(tmp.path()), "tsc", &line("shared.ts"));
    app.finish_project_check_for_test(tmp.path(), &line("shared.ts"), "", false);
    assert_eq!(
        app.status, "Whole-project check: 1 problem",
        "the pane's row for the same file is not the sweep's to count"
    );

    let mut pane_first = App::new(tmp.path().to_path_buf()).unwrap();
    pane_first.apply_build_scan(1, Some(tmp.path()), "tsc", &line("shared.ts"));
    pane_first.finish_project_check_for_test(
        tmp.path(),
        &format!("{}{}", line("shared.ts"), line("only.ts")),
        "",
        false,
    );
    assert_eq!(
        pane_first.status, "Whole-project check: 2 problems",
        "the sweep found two, even though a pane got to one of them first"
    );

    // Count is the sweep's own, independent of LSP rows and OpenFiles scope.
    let mut scoped = App::new(tmp.path().to_path_buf()).unwrap();
    scoped.lsp.diagnostics.insert(
        other,
        std::collections::HashMap::from([(
            String::from("rust-analyzer"),
            vec![diag(0, 4, DiagnosticSeverity::Error)],
        )]),
    );
    scoped.finish_project_check_for_test(tmp.path(), &line("only.ts"), "", false);
    assert_eq!(scoped.status, "Whole-project check: 1 problem");
    assert!(scoped.problems.total_count() > 1);
    scoped.problems.scope = crate::widgets::problems::ProblemScope::OpenFiles;
    scoped.rebuild_problems();
    scoped.finish_project_check_for_test(tmp.path(), &line("only.ts"), "", false);
    assert_eq!(
        scoped.status, "Whole-project check: 1 problem",
        "the scope filters the PANEL, not what the sweep found"
    );
}

/// #1291: whole-project TypeScript check resolves solution-style `references`,
/// checks roots that also own files alongside their references, and walks
/// nested solution references to leaves without looping on cycles.
#[cfg(unix)]
#[test]
fn project_check_resolves_referenced_root_and_nested_tsconfigs() {
    // Solution-style tsconfig ("files": [] + references).
    let solution = fake_tsc_workspace(
        r#"{
  // Vite's layout
  "files": [],
  "references": [{ "path": "./tsconfig.app.json" }, { "path": "./tsconfig.node.json" }],
}"#,
    );
    let (status, calls) = run_project_check(&solution);
    assert_eq!(
        calls,
        "-p ./tsconfig.app.json --noEmit\n-p ./tsconfig.node.json --noEmit\n"
    );
    assert_eq!(status, "Whole-project check: 1 problem");

    // Root with its own files AND references checks both.
    let mixed = fake_tsc_workspace(
        r#"{ "include": ["src"], "references": [{ "path": "./tsconfig.app.json" }] }"#,
    );
    let (status, calls) = run_project_check(&mixed);
    assert_eq!(calls, "--noEmit\n-p ./tsconfig.app.json --noEmit\n");
    assert_eq!(status, "Whole-project check: 1 problem");

    // Nested solution reference with a cycle back to root resolves to its leaf.
    let nested = fake_tsc_workspace(r#"{ "files": [], "references": [{ "path": "./web" }] }"#);
    std::fs::create_dir_all(nested.path().join("web")).unwrap();
    std::fs::write(
        nested.path().join("web/tsconfig.json"),
        r#"{ "files": [], "references": [{ "path": "./tsconfig.app.json" }, { "path": ".." }] }"#,
    )
    .unwrap();
    std::fs::write(nested.path().join("web/tsconfig.app.json"), "{}").unwrap();
    let (status, calls) = run_project_check(&nested);
    assert_eq!(calls, "-p ./web/./tsconfig.app.json --noEmit\n");
    assert_eq!(status, "Whole-project check: 1 problem");
}

/// #2562: a check whose thread crashed is no longer running. The crash
/// notice tells the user; the next Check Project then runs, instead of
/// answering "A whole-project check is already running" until a restart.
#[cfg(unix)]
#[test]
fn a_project_check_whose_thread_crashed_lets_the_next_one_run() {
    let tmp = fake_tsc_workspace(r#"{ "files": ["src/main.ts"] }"#);
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.project_check = Some(
        crate::jobs::Job::spawn("check-project", crate::jobs::Start::Now, || {
            panic!("the check crashed (on purpose, in a test)")
        })
        .unwrap(),
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(1),
        "the crashed check to settle",
        || {
            app.drain_project_check();
            app.project_check.is_none()
        },
    );
    app.run_command(crate::widgets::command_palette::Command::ProblemsCheckProject);
    assert_eq!(app.status, "Checking the whole project...");
    assert!(app.project_check.is_some(), "the next check started");
}

/// A diagnostic for the Problems panel, as a language server reports it.
fn problem(
    line: u32,
    severity: crate::lsp::manager::DiagnosticSeverity,
    message: &str,
) -> crate::widgets::problems::ProblemItem {
    crate::widgets::problems::ProblemItem {
        line,
        col: 0,
        col_utf16: true,
        severity,
        message: message.into(),
        source: "ruff".into(),
        code: None,
        related: Vec::new(),
    }
}

/// #1540: accessibility snapshots announce the Problems tab with its counts,
/// top entry, and rule code when present.
#[test]
fn the_problems_tab_is_announced_with_its_counts_and_top_entry() {
    use crate::lsp::manager::DiagnosticSeverity::{Error, Warning};
    let tmp = tempfile::tempdir().unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.focus = Pane::Terminal;
    app.bottom_panel_tab = BottomPanelTab::Problems;
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Problems, no problems");
    assert_eq!(snap.item, None);
    app.problems
        .set_groups(vec![crate::widgets::problems::ProblemGroup {
            path: tmp.path().join("app.py"),
            name: "app.py".into(),
            rel_dir: String::new(),
            items: vec![
                problem(3, Error, "Undefined name `totl`"),
                problem(4, Error, "Type mismatch"),
                problem(4, Warning, "Unused variable"),
            ],
        }]);
    let snap = app.a11y_snapshot();
    assert_eq!(snap.focus, "Problems, 2 errors, 1 warning");
    assert_eq!(
        snap.item.as_deref(),
        Some("app.py line 4: Undefined name `totl` (ruff)")
    );
    let mut coded = problem(0, Error, "`os` imported but unused");
    coded.code = Some(crate::lsp::manager::DiagnosticCode {
        value: String::from("F401"),
        source: Some(String::from("Ruff")),
        href: None,
    });
    app.problems
        .set_groups(vec![crate::widgets::problems::ProblemGroup {
            path: tmp.path().join("app.py"),
            name: "app.py".into(),
            rel_dir: String::new(),
            items: vec![coded],
        }]);
    assert_eq!(
        app.a11y_snapshot().item.as_deref(),
        Some("app.py line 1: `os` imported but unused (Ruff(F401))")
    );
}

/// #948: unrelated terminal commands (`ls`, `git status`, `cd`, `cat`) in the
/// same pane never wipe PROBLEMS produced by an earlier build, traceback, or
/// custom matcher; rerunning the matching producer clean clears only its own
/// rows.
#[test]
fn unrelated_terminal_commands_preserve_problems_until_producer_reruns() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("proj");
    std::fs::create_dir(&cwd).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.matchers = std::sync::Arc::new(crate::problem_matchers::MatcherSet::from_json(
        r##"[ { "name": "mylint",
               "pattern": "^(?P<file>\\S+):(?P<line>\\d+):(?P<col>\\d+) (?P<severity>\\w+) (?P<message>.+)$",
               "severity_map": { "E": "error" },
               "applies_to": "python3 mylint.py*" } ]"##,
    ));

    // 1. Python traceback in pane 0 survives `ls`, `git status`, `cd`, `cat`.
    let traceback = "Traceback (most recent call last):\n  File \"accounts.py\", line 2, in <module>\n    print(DB)\nNameError: name 'DB' is not defined\n";
    assert!(app.apply_build_scan(0, Some(&cwd), "python3 app.py", traceback));
    assert_eq!(app.problems.total_count(), 1);
    for cmd in ["ls -la", "git status --short", "cd src", "cat accounts.py"] {
        assert!(
            !app.apply_build_scan(0, Some(&cwd), cmd, "some output\n"),
            "{cmd} must not wipe python traceback problems"
        );
        assert_eq!(app.problems.total_count(), 1, "after {cmd}");
    }

    // 2. Running a custom matcher in the same pane adds its rows alongside
    //    the python traceback without wiping it, and survives `ls` / `python3`.
    let lint_out = "src/a.py:3:1 E bad style\n";
    assert!(app.apply_build_scan(0, Some(&cwd), "python3 mylint.py", lint_out));
    assert_eq!(app.problems.total_count(), 2);
    assert!(!app.apply_build_scan(0, Some(&cwd), "ls", "accounts.py\n"));
    assert_eq!(app.problems.total_count(), 2);

    // 3. Rerunning `python3 app.py` clean clears the `python` traceback while
    //    leaving `mylint`'s row intact (because `applies_to` is `python3 mylint.py*`).
    assert!(app.apply_build_scan(0, Some(&cwd), "python3 app.py", "ok\n"));
    assert_eq!(app.problems.total_count(), 1);
    assert_eq!(app.problems.groups()[0].items[0].source, "mylint");

    // 4. Rerunning `python3 mylint.py` clean clears `mylint`'s row.
    assert!(app.apply_build_scan(0, Some(&cwd), "python3 mylint.py", "clean\n"));
    assert!(app.problems.groups().is_empty());
}

/// #948 review: a user matcher scoped to a command family (`cargo *`) runs
/// alongside the built-ins, so a clean rerun within that family still clears
/// the built-in rows (`cargo  build`, `cargo check` after `cargo build`),
/// while a scoped command leaves another command's rows alone.
#[test]
fn a_scoped_user_matcher_does_not_stop_its_family_clearing_builtin_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("proj");
    std::fs::create_dir(&cwd).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.matchers = std::sync::Arc::new(crate::problem_matchers::MatcherSet::from_json(
        r##"[ { "name": "cargo-notes",
               "pattern": "^NOTE (?P<file>\\S+):(?P<line>\\d+):(?P<col>\\d+) (?P<message>.+)$",
               "applies_to": "cargo *" } ]"##,
    ));
    let rustc = "error[E0425]: cannot find value `x` in this scope\n --> src/main.rs:2:5\n";
    for clean in ["cargo  build", "cargo check"] {
        assert!(app.apply_build_scan(0, Some(&cwd), "cargo build", rustc));
        assert_eq!(app.problems.total_count(), 1, "{clean}: fixture");
        assert!(app.apply_build_scan(0, Some(&cwd), clean, "Finished\n"));
        assert_eq!(app.problems.total_count(), 0, "{clean} clears rustc's rows");
    }
    // A command the glob claims is not a rerun of a traceback's script.
    let traceback = "Traceback (most recent call last):\n  File \"app.py\", line 2, in <module>\nNameError: name 'x' is not defined\n";
    assert!(app.apply_build_scan(0, Some(&cwd), "python3 app.py", traceback));
    assert!(!app.apply_build_scan(0, Some(&cwd), "cargo build", "Finished\n"));
    assert_eq!(app.problems.total_count(), 1, "cargo kept python's row");
}

/// #948 review: a user matcher may share a built-in's name. Rows the
/// built-in `go` matcher found under `go build` go when `go build` reruns
/// clean, though a user matcher named `go` is scoped to `mygo*`.
#[test]
fn a_user_matcher_sharing_a_builtin_name_does_not_own_its_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("proj");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::write(cwd.join("main.go"), "package main\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.matchers = std::sync::Arc::new(crate::problem_matchers::MatcherSet::from_json(
        r##"[ { "name": "go",
               "pattern": "^MYGO (?P<file>\\S+):(?P<line>\\d+):(?P<col>\\d+) (?P<message>.+)$",
               "applies_to": "mygo*" } ]"##,
    ));
    assert!(app.apply_build_scan(
        0,
        Some(&cwd),
        "go build ./...",
        "main.go:3:2: undefined: x\n"
    ));
    assert_eq!(app.problems.total_count(), 1);
    assert!(app.apply_build_scan(0, Some(&cwd), "go build ./...", ""));
    assert_eq!(app.problems.total_count(), 0, "the clean rerun cleared it");
    // The user matcher's own rows still go only when its glob claims the
    // command.
    assert!(app.apply_build_scan(0, Some(&cwd), "mygo lint", "MYGO main.go:1:1 bad\n"));
    assert!(!app.apply_build_scan(0, Some(&cwd), "go build ./...", ""));
    assert_eq!(app.problems.total_count(), 1, "go build is not mygo");
    assert!(app.apply_build_scan(0, Some(&cwd), "mygo lint", "ok\n"));
    assert_eq!(app.problems.total_count(), 0);
}

/// #948 review: the runner alone is not the producer. After `npm run build`
/// reports TypeScript errors, `npm --version` and `npm run test` keep them;
/// `npm run build` clean clears them.
#[test]
fn a_runner_asked_for_something_else_keeps_its_scripts_problems() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("proj");
    std::fs::create_dir(&cwd).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let tsc = "src/a.ts(3,5): error TS2304: Cannot find name 'x'.\n";
    assert!(app.apply_build_scan(0, Some(&cwd), "npm run build", tsc));
    assert_eq!(app.problems.total_count(), 1);
    for cmd in ["npm --version", "npm run test"] {
        assert!(
            !app.apply_build_scan(0, Some(&cwd), cmd, "10.9.0\n"),
            "{cmd}"
        );
        assert_eq!(app.problems.total_count(), 1, "after {cmd}");
    }
    assert!(app.apply_build_scan(0, Some(&cwd), "npm run build", "done\n"));
    assert_eq!(app.problems.total_count(), 0);
}

/// Seed the build-diagnostic store the way a finished build does.
fn seed_build_rows(app: &mut App, rows: &[(&std::path::Path, u32, u32, &str)]) {
    use crate::lsp::manager::DiagnosticSeverity;
    for (path, line, col, msg) in rows {
        app.build_diagnostics
            .entry(path.to_path_buf())
            .or_default()
            .push((
                1,
                crate::widgets::problems::ProblemItem {
                    line: *line,
                    col: *col,
                    col_utf16: false,
                    severity: DiagnosticSeverity::Warning,
                    message: (*msg).to_string(),
                    source: String::from("build"),
                    code: None,
                    related: Vec::new(),
                },
            ));
    }
    app.rebuild_problems();
}

#[test]
fn f8_steps_through_matching_problems_and_alt_keeps_the_walk_in_one_file() {
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.c");
    let b = tmp.path().join("b.c");
    std::fs::write(&a, "int a;\nint b;\nint c;\n").unwrap();
    std::fs::write(&b, "int d;\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    seed_build_rows(
        &mut app,
        &[
            (&a, 0, 1, "first!"),
            (&a, 1, 2, "skip"),
            (&a, 2, 3, "last!"),
            (&b, 0, 4, "elsewhere"),
        ],
    );
    let step = |app: &mut App, mods| app.handle_key(key(KeyCode::F(8), mods)).unwrap();
    step(&mut app, KeyModifiers::NONE);
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 1));
    assert!(app.perf.status_span().is_none());
    step(&mut app, KeyModifiers::ALT | KeyModifiers::SHIFT);
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (2, 3));
    step(&mut app, KeyModifiers::ALT);
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (0, 1));
    step(&mut app, KeyModifiers::SHIFT);
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    assert!(!app.screencast.is_on());
    app.problems.push_filter_char('!');
    step(&mut app, KeyModifiers::ALT);
    assert!(app.status.contains("No matching problems in this file"));
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    step(&mut app, KeyModifiers::NONE);
    assert!(
        app.status.contains("Problem 1/2") && app.status.contains("first"),
        "{}",
        app.status
    );
    step(&mut app, KeyModifiers::NONE);
    assert!(
        app.status.contains("Problem 2/2") && app.status.contains("last"),
        "{}",
        app.status
    );
    assert_eq!(app.problems.top_diagnostic().unwrap().1.line, 2);
    app.run_command(crate::widgets::command_palette::Command::TogglePerfHud);
    assert!(app.perf.status_span().is_some());
}

#[test]
fn problems_down_enter_keeps_focus_for_the_next_jump_and_opens_related_utf16_locations() {
    use crate::lsp::manager::DiagnosticSeverity::Error;
    use crate::widgets::problems::{ProblemGroup, ProblemRelated};
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("a.rs");
    let other = tmp.path().join("b.rs");
    std::fs::write(&source, "first\nsecond\n").unwrap();
    std::fs::write(&other, "\u{1f600}abc\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.set_bottom_panel_tab(BottomPanelTab::Problems);
    let mut first = problem(0, Error, "first");
    first.related.push(ProblemRelated {
        path: other.clone(),
        rel_path: "b.rs".into(),
        line: 0,
        col: 3,
        message: "defined here".into(),
    });
    app.problems.set_groups(vec![ProblemGroup {
        path: source.clone(),
        name: "a.rs".into(),
        rel_dir: String::new(),
        items: vec![first, problem(1, Error, "second")],
    }]);
    draw(&mut app, 110, 29);
    let jump = |app: &mut App, direction| {
        app.handle_key(key(direction, KeyModifiers::NONE)).unwrap();
        app.handle_key(key(KeyCode::Enter, KeyModifiers::NONE))
            .unwrap();
        assert!(app.focus == Pane::Terminal);
        assert_eq!(app.bottom_panel_tab, BottomPanelTab::Problems);
    };
    jump(&mut app, KeyCode::Down);
    assert_eq!(app.editor.path.as_deref(), Some(source.as_path()));
    assert_eq!(app.editor.cursor_row, 0);
    jump(&mut app, KeyCode::Down);
    assert_eq!(app.editor.path.as_deref(), Some(other.as_path()));
    assert_eq!(app.editor.cursor_col, 2);
    jump(&mut app, KeyCode::Down);
    assert_eq!(app.editor.path.as_deref(), Some(source.as_path()));
    assert_eq!(app.editor.cursor_row, 1);
    jump(&mut app, KeyCode::Up);
    assert_eq!(app.editor.path.as_deref(), Some(other.as_path()));
}

/// Next/Previous Problem walk across files and wrap, handle empty lists and
/// mid-file carets, step past clamped-EOL and shared positions, visit every
/// entry once around mixed UTF-16/char columns, and skip missing files (or
/// report `Open failed` when none open).
#[test]
fn go_to_next_and_previous_problem_walk_wrap_and_edge_cases() {
    use crate::lsp::manager::DiagnosticSeverity;
    use crate::widgets::command_palette::Command;
    let next = Command::from_id("next_problem").expect("next_problem id");
    let prev = Command::from_id("previous_problem").expect("previous_problem id");

    // Empty list, cross-file walk & wrap, caret between entries / before first.
    let tmp = tempfile::tempdir().unwrap();
    let a = tmp.path().join("a.c");
    let b = tmp.path().join("b.c");
    std::fs::write(&a, "int a;\nint b;\nint c;\nint d;\n").unwrap();
    std::fs::write(&b, "int e;\nint f;\n").unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    app.run_command(next);
    assert_eq!(app.status, "No problems");
    seed_build_rows(
        &mut app,
        &[(&a, 1, 4, "one"), (&a, 3, 1, "two"), (&b, 1, 2, "three")],
    );
    app.run_command(next);
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 4));
    assert!(
        app.status.contains("Problem 1/3") && app.status.contains("one"),
        "{}",
        app.status
    );
    app.run_command(next);
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (3, 1));
    app.run_command(next);
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 2));
    app.run_command(next);
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (1, 4));
    app.run_command(prev);
    assert_eq!(app.editor.path.as_deref(), Some(b.as_path()));
    app.run_command(prev);
    assert_eq!(app.editor.path.as_deref(), Some(a.as_path()));
    assert_eq!((app.editor.cursor_row, app.editor.cursor_col), (3, 1));
    app.editor.cursor_row = 2;
    app.editor.cursor_col = 0;
    app.run_command(next);
    assert_eq!(app.editor.cursor_row, 3, "the first entry after the caret");
    app.editor.cursor_row = 0;
    app.run_command(prev);
    assert_eq!(
        app.editor.path.as_deref(),
        Some(b.as_path()),
        "before the first wraps to the last"
    );

    // Clamped past EOL and shared positions still walk every entry and wrap.
    let mut shared = App::new(tmp.path().to_path_buf()).unwrap();
    seed_build_rows(
        &mut shared,
        &[
            (&a, 0, 50, "past the end"),
            (&a, 2, 1, "first here"),
            (&a, 2, 1, "second here"),
        ],
    );
    for want in ["past the end", "first here", "second here", "past the end"] {
        shared.run_command(next);
        assert!(shared.status.contains(want), "{}", shared.status);
    }

    // Mixed UTF-16 and char columns on an astral-character line visit each once.
    let astral = tmp.path().join("astral.c");
    std::fs::write(&astral, "\u{1f600}\u{1f600}abc\n").unwrap();
    let mut mixed = App::new(tmp.path().to_path_buf()).unwrap();
    let row = |col: u32, col_utf16: bool, msg: &str| {
        (
            1,
            crate::widgets::problems::ProblemItem {
                line: 0,
                col,
                col_utf16,
                severity: DiagnosticSeverity::Warning,
                message: msg.to_string(),
                source: String::from("build"),
                code: None,
                related: Vec::new(),
            },
        )
    };
    mixed
        .build_diagnostics
        .entry(astral)
        .or_default()
        .extend([row(3, false, "at b"), row(4, true, "at a")]);
    mixed
        .build_diagnostics
        .entry(b.clone())
        .or_default()
        .push(row(0, false, "in b.c"));
    mixed.rebuild_problems();
    let seen: Vec<String> = (0..3)
        .map(|_| {
            mixed.run_command(next);
            mixed.status.clone()
        })
        .collect();
    for msg in ["at a", "at b", "in b.c"] {
        assert_eq!(
            seen.iter().filter(|s| s.contains(msg)).count(),
            1,
            "{msg} once in a round: {seen:?}"
        );
    }

    // Missing file is skipped; when no entry opens, reports Open failed.
    let gone = tmp.path().join("a_gone.c");
    let mut skip = App::new(tmp.path().to_path_buf()).unwrap();
    seed_build_rows(&mut skip, &[(&gone, 0, 1, "lost"), (&b, 0, 4, "found")]);
    skip.run_command(next);
    assert_eq!(skip.editor.path.as_deref(), Some(b.as_path()));
    assert!(skip.status.contains("found"), "{}", skip.status);

    let mut alone = App::new(tmp.path().to_path_buf()).unwrap();
    seed_build_rows(&mut alone, &[(&gone, 0, 1, "lost")]);
    alone.run_command(next);
    assert!(alone.status.starts_with("Open failed"), "{}", alone.status);
}

/// #2848, #2863: PROBLEMS scrollbar track-presses jump and thumb-drags scroll
/// the list, while a drag begun on OUTPUT's scrollbar leaves PROBLEMS alone
/// after switching tabs mid-drag.
#[test]
fn problems_scrollbar_handles_press_drag_and_ignores_output_bar_drag() {
    use crate::lsp::manager::DiagnosticSeverity;
    use crate::widgets::problems::ProblemHit;
    use crossterm::event::{MouseButton, MouseEventKind};
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("many.rs");
    std::fs::write(&file, "fn a() {}\n".repeat(120)).unwrap();
    let mut app = App::new(tmp.path().to_path_buf()).unwrap();
    let diagnostics = (0..120)
        .map(|line| crate::lsp::manager::Diagnostic {
            start_line: line,
            start_char: 3,
            end_line: line,
            end_char: 4,
            severity: DiagnosticSeverity::Warning,
            message: format!("warning on line {line}"),
            tags: Default::default(),
            code: None,
            origin: None,
        })
        .collect();
    app.lsp.diagnostics.insert(
        file,
        std::collections::HashMap::from([(String::from("rustc"), diagnostics)]),
    );
    app.rebuild_problems();
    app.bottom_panel_tab = BottomPanelTab::Problems;

    let backend = ratatui::backend::TestBackend::new(140, 50);
    let mut term = ratatui::Terminal::new(backend).unwrap();
    term.draw(|f| app.render(f)).unwrap();
    let bar = app.problems.last_scrollbar;
    assert!(
        bar.width > 0 && bar.height > 2,
        "120 problems in the panel must draw a scrollbar"
    );
    let top_line = |app: &App| match app.problems.hit_at(bar.y) {
        Some(ProblemHit::Diagnostic { line, .. }) => Some(line),
        _ => None,
    };
    assert!(matches!(
        app.problems.hit_at(bar.y),
        Some(ProblemHit::Header(_))
    ));

    // Press near track foot jumps down; dragging back to top returns header.
    let foot = bar.y + bar.height - 1;
    app.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), bar.x, foot));
    term.draw(|f| app.render(f)).unwrap();
    let jumped = top_line(&app);
    assert!(
        jumped.is_some_and(|l| l > 20),
        "pressing the foot must jump down, top row is {jumped:?}"
    );
    app.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), bar.x, bar.y));
    term.draw(|f| app.render(f)).unwrap();
    assert!(matches!(
        app.problems.hit_at(bar.y),
        Some(ProblemHit::Header(_))
    ));
    app.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), bar.x, bar.y));
    assert!(app.gesture.is_none(), "the release ends the drag");

    // #2863: drag begun on OUTPUT's bar must not scroll PROBLEMS after tab switch.
    let channel = "Tab Switch Drag 2863";
    for i in 0..200 {
        crate::output::push(
            channel,
            crate::output::OutputLevel::Info,
            &format!("log line {i:03}"),
        );
    }
    app.output.sync();
    assert!(app.output.select_by_name(channel));
    app.bottom_panel_tab = BottomPanelTab::Output;
    term.draw(|f| app.render(f)).unwrap();
    let out_bar = app.output.last_scrollbar;
    assert!(
        out_bar.width > 0 && out_bar.height > 2,
        "OUTPUT draws a scrollbar"
    );
    app.handle_mouse(mouse(
        MouseEventKind::Down(MouseButton::Left),
        out_bar.x,
        out_bar.y,
    ));

    app.set_bottom_panel_tab(BottomPanelTab::Problems);
    term.draw(|f| app.render(f)).unwrap();
    let problems_bar = app.problems.last_scrollbar;
    assert!(problems_bar.width > 0, "PROBLEMS draws a scrollbar");
    assert!(matches!(
        app.problems.hit_at(problems_bar.y),
        Some(ProblemHit::Header(_))
    ));

    let out_foot = out_bar.y + out_bar.height - 1;
    app.handle_mouse(mouse(
        MouseEventKind::Drag(MouseButton::Left),
        out_bar.x,
        out_foot,
    ));
    term.draw(|f| app.render(f)).unwrap();
    assert!(
        matches!(
            app.problems.hit_at(problems_bar.y),
            Some(ProblemHit::Header(_))
        ),
        "a drag begun on OUTPUT's bar must not scroll PROBLEMS"
    );
    app.handle_mouse(mouse(
        MouseEventKind::Up(MouseButton::Left),
        out_bar.x,
        out_foot,
    ));
}

/// #2896, #2903: switching workspace root empties old build/LSP problems and
/// badge count, and lets go of any pending whole-project check from the old
/// workspace.
#[test]
fn workspace_switch_clears_old_problems_badge_and_pending_check() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let file = a.path().join("t.c");
    std::fs::write(&file, "int u;\n").unwrap();
    let mut app = App::new(a.path().to_path_buf()).unwrap();
    let row = crate::build_matchers::BuildDiag {
        file: String::from("t.c"),
        line: 1,
        col: 5,
        severity: crate::lsp::manager::DiagnosticSeverity::Warning,
        message: String::from("unused"),
        column_unit: None,
        source: String::from("build"),
        needs_file: false,
    };
    app.install_build_diags(
        7,
        Some(a.path()),
        vec![row],
        crate::build_matchers::DEFAULT_TABSTOP,
    );
    app.lsp.diagnostics.insert(
        file,
        std::collections::HashMap::from([(
            String::from("clangd"),
            vec![crate::lsp::manager::Diagnostic {
                start_line: 0,
                start_char: 4,
                end_line: 0,
                end_char: 5,
                severity: crate::lsp::manager::DiagnosticSeverity::Warning,
                message: String::from("unused variable"),
                tags: Default::default(),
                code: None,
                origin: None,
            }],
        )]),
    );
    app.rebuild_problems();
    app.refresh_problems_badge();
    assert_eq!(app.problems.total_count(), 2);

    #[cfg(unix)]
    {
        std::fs::create_dir_all(a.path().join("src")).unwrap();
        std::fs::write(a.path().join("src/x.ts"), "let x: number = 's';\n").unwrap();
        app.queue_project_check_result_for_test(
            a.path(),
            "src/x.ts(1,5): error TS2322: Type 'string' is not assignable to type 'number'.\n",
            "",
            false,
        );
    }

    app.change_workspace_root(b.path().to_path_buf());
    app.settle_workspace_load();
    assert_eq!(
        app.problems.total_count(),
        0,
        "PROBLEMS lists nothing from the workspace that was left"
    );
    assert_eq!(app.problems_badge_count, 0, "and its badge counts nothing");
    assert!(app.status.starts_with("Workspace root:"), "{}", app.status);

    #[cfg(unix)]
    {
        assert!(app.project_check.is_none(), "the old project's check");
        app.drain_project_check();
        app.rebuild_problems();
        assert_eq!(app.problems.total_count(), 0, "{}", app.status);
    }
}

/// #2903 review: letting go of the old project's check at a workspace
/// switch stops its checker. Kept running, the old project's compile went on
/// beside the new one's, one more for each switch.
#[cfg(target_os = "linux")]
#[test]
fn a_workspace_switch_stops_the_old_projects_checker() {
    use std::os::unix::fs::PermissionsExt as _;
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    std::fs::write(
        a.path().join("tsconfig.json"),
        r#"{ "files": ["main.ts"] }"#,
    )
    .unwrap();
    std::fs::write(a.path().join("main.ts"), "let n = 1;\n").unwrap();
    let bin = a.path().join("node_modules/.bin");
    std::fs::create_dir_all(&bin).unwrap();
    // A checker that says where it is, then compiles for half a minute.
    std::fs::write(
        bin.join("tsc"),
        "#!/bin/sh\necho $$ > pid.tmp && mv pid.tmp pid\nexec sleep 30\n",
    )
    .unwrap();
    std::fs::set_permissions(bin.join("tsc"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut app = App::new(a.path().to_path_buf()).unwrap();
    app.run_command(crate::widgets::command_palette::Command::ProblemsCheckProject);
    assert!(app.project_check.is_some(), "{}", app.status);
    let pid_file = a.path().join("pid");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !pid_file.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "the checker never started"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();

    app.change_workspace_root(b.path().to_path_buf());
    app.settle_workspace_load();
    let running = |pid: i32| {
        std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| {
                let after = stat.rsplit_once(')')?.1.to_string();
                after.split_whitespace().next().map(|state| state != "Z")
            })
            .unwrap_or(false)
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while running(pid) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        !running(pid),
        "the old project's checker is still compiling"
    );
}

/// #1105: `is_project_check_trigger_file` accepts TS/JS/JSON files under the
/// workspace root and ignores unrelated extensions, `node_modules`/`.git`, and
/// files outside the workspace.
#[test]
fn project_check_trigger_file_filters_extensions_root_and_noise_dirs() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for yes in [
        "src/app.ts",
        "src/App.tsx",
        "src/mod.mts",
        "src/mod.cts",
        "src/util.js",
        "src/View.jsx",
        "src/esm.mjs",
        "src/cjs.cjs",
        "tsconfig.json",
        "SRC/UPPER.TS",
    ] {
        assert!(
            App::is_project_check_trigger_file(root, &root.join(yes)),
            "expected trigger for {yes}"
        );
    }
    for no in [
        "README.md",
        "src/lib.rs",
        "node_modules/pkg/index.ts",
        ".git/config.json",
        "Makefile",
    ] {
        assert!(
            !App::is_project_check_trigger_file(root, &root.join(no)),
            "did not expect trigger for {no}"
        );
    }
    let outside = tempfile::tempdir().unwrap();
    assert!(!App::is_project_check_trigger_file(
        root,
        &outside.path().join("other.ts")
    ));
}

/// #1105: the whole-project check runs automatically once after opening a
/// workspace with `tsconfig.json` and re-runs on a debounce after saving a
/// TypeScript/JavaScript/JSON file, replacing stale errors in PROBLEMS and
/// updating the status-bar badge count without clobbering status messages.
#[cfg(unix)]
#[test]
fn whole_project_check_auto_runs_on_startup_and_clears_fixed_errors_after_save() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("node_modules/.bin")).unwrap();
    std::fs::write(root.join("tsconfig.json"), r#"{ "include": ["src"] }"#).unwrap();
    let app_ts = root.join("src/app.ts");
    std::fs::write(&app_ts, "export const x: number = BAD;\n").unwrap();
    let readme = root.join("README.md");
    std::fs::write(&readme, "hello\n").unwrap();

    // Fake `tsc` that inspects `src/app.ts` and emits TS2322 while `BAD` is
    // present, then exits cleanly once the file is fixed.
    let tsc = root.join("node_modules/.bin/tsc");
    std::fs::write(
        &tsc,
        "#!/bin/sh\n\
         echo run >> calls.log\n\
         if grep -q BAD src/app.ts; then\n\
           echo 'src/app.ts(1,14): error TS2322: Type string is not assignable to type number.'\n\
           exit 2\n\
         fi\n\
         exit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&tsc, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut app = App::new(root.to_path_buf()).unwrap();
    assert!(App::startup_project_check_due("").is_none());
    assert!(App::startup_project_check_due("unknown").is_none());
    app.problems_project_scope = String::from("auto");
    app.arm_startup_project_check();
    assert!(
        app.project_check_auto_due.is_some(),
        "opening a workspace with tsconfig.json must arm the startup auto-run"
    );

    // Fire the startup auto-run past its debounce.
    let later = std::time::Instant::now() + std::time::Duration::from_secs(2);
    app.tick_auto_project_check_at(later);
    assert!(app.project_check.is_some(), "startup auto-run must spawn");
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "startup auto project check to settle",
        || {
            app.drain_project_check();
            app.project_check.is_none()
        },
    );
    assert_eq!(app.problems.total_count(), 1);
    assert_eq!(app.problems_badge_count, 1);

    // Saving a non-TS/JS/JSON file does not schedule an auto-run.
    app.editor.open_pinned(&readme).unwrap();
    app.editor.lines[0] = String::from("updated");
    app.editor.mark_dirty();
    app.save();
    assert!(
        app.project_check_auto_due.is_none(),
        "saving README.md must not arm a TypeScript project check"
    );

    // Fix src/app.ts and save: the debounced auto-run must re-run and clear the
    // stale tsc diagnostic from PROBLEMS and the badge.
    app.editor.open_pinned(&app_ts).unwrap();
    app.editor.lines[0] = String::from("export const x: number = 42;");
    app.editor.mark_dirty();
    app.save();
    assert!(
        app.project_check_auto_due.is_some(),
        "saving src/app.ts must arm a debounced project check"
    );
    let saved_status = app.status.clone();
    assert!(
        app.tick_auto_project_check_at(
            std::time::Instant::now() + std::time::Duration::from_secs(2)
        ) || app.project_check.is_some(),
        "debounced post-save check must spawn"
    );
    assert!(app.project_check.is_some());
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "post-save auto project check to settle",
        || {
            app.drain_project_check();
            app.project_check.is_none()
        },
    );
    assert_eq!(
        app.problems.total_count(),
        0,
        "stale TS2322 row must disappear after save auto-run"
    );
    assert_eq!(app.problems_badge_count, 0);
    assert_eq!(
        app.status, saved_status,
        "background auto-run must not clobber the save confirmation"
    );
    let calls = std::fs::read_to_string(root.join("calls.log")).unwrap();
    assert_eq!(calls.lines().count(), 2, "startup + post-save = 2 runs");
}

/// #1105: saves made while a whole-project check is already in flight coalesce
/// into one follow-up run instead of being dropped; `off` suppresses auto-runs;
/// and an over-cap workspace under `auto` declines without spawning `tsc` and
/// emits the one-time size hint.
#[cfg(unix)]
#[test]
fn whole_project_check_coalesces_saves_and_respects_off_and_cap() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("node_modules/.bin")).unwrap();
    std::fs::write(root.join("tsconfig.json"), r#"{ "include": ["src"] }"#).unwrap();
    let app_ts = root.join("src/app.ts");
    std::fs::write(&app_ts, "export const n = 1;\n").unwrap();
    std::fs::write(root.join("src/extra.ts"), "export const m = 2;\n").unwrap();

    // Fake `tsc` that blocks on a gate file during its first run so we can save
    // multiple times while the check is genuinely in flight.
    let tsc = root.join("node_modules/.bin/tsc");
    std::fs::write(
        &tsc,
        "#!/bin/sh\n\
         echo run >> calls.log\n\
         if [ ! -f run1.done ]; then\n\
           touch run1.started\n\
           while [ ! -f run1.release ]; do sleep 0.01; done\n\
           touch run1.done\n\
         fi\n\
         exit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&tsc, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut app = App::new(root.to_path_buf()).unwrap();
    app.problems_project_scope = String::from("on");
    app.project_check_auto_due = None;

    // 1) Over-cap workspace under `auto` declines without spawning `tsc`, shows
    // the one-time hint, and does not re-walk on subsequent saves.
    app.problems_project_scope = String::from("auto");
    app.project_check_auto_limit = 1; // tsconfig.json + 2 ts files > 1
    app.note_saved_file_for_project_check(&app_ts);
    app.tick_auto_project_check_at(std::time::Instant::now() + std::time::Duration::from_secs(2));
    assert!(app.project_check.is_some());
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "over-cap auto check to decline",
        || {
            app.sync_explorer_panels();
            app.project_check.is_none()
        },
    );
    assert!(
        !root.join("calls.log").exists(),
        "over-cap auto run must not invoke tsc"
    );
    assert!(app.project_check_auto_too_large);
    assert!(
        app.status.contains("too large"),
        "expected size hint, got {:?}",
        app.status
    );
    app.note_saved_file_for_project_check(&app_ts);
    assert!(
        app.project_check_auto_due.is_none(),
        "subsequent saves in an over-cap auto workspace must not re-arm"
    );

    // 2) `off` never schedules auto-runs.
    app.problems_project_scope = String::from("off");
    app.project_check_auto_too_large = false;
    app.note_saved_file_for_project_check(&app_ts);
    assert!(app.project_check_auto_due.is_none());

    // 3) Switching to `on` overrides the cap; multiple saves while run #1 is in
    // flight coalesce into exactly ONE follow-up run (#2).
    app.problems_project_scope = String::from("on");
    app.note_saved_file_for_project_check(&app_ts);
    app.tick_auto_project_check_at(std::time::Instant::now() + std::time::Duration::from_secs(2));
    assert!(app.project_check.is_some());
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "run1 to enter fake tsc",
        || root.join("run1.started").exists(),
    );

    // Save three times while run #1 is still running.
    for _ in 0..3 {
        app.note_saved_file_for_project_check(&app_ts);
    }
    assert!(
        app.project_check_auto_due.is_some(),
        "saves during an in-flight check must stay armed"
    );
    // Ticking while run #1 is still running must keep the deadline armed.
    app.tick_auto_project_check_at(std::time::Instant::now() + std::time::Duration::from_secs(2));
    assert!(app.project_check_auto_due.is_some());

    // Release run #1 and let it finish; then fire the coalesced follow-up.
    std::fs::write(root.join("run1.release"), "").unwrap();
    crate::test_budget::await_spawned(std::time::Duration::from_secs(5), "run1 to settle", || {
        app.drain_project_check();
        app.project_check.is_none()
    });
    app.tick_auto_project_check_at(std::time::Instant::now() + std::time::Duration::from_secs(2));
    assert!(
        app.project_check.is_some(),
        "coalesced follow-up run must launch after run #1 finishes"
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "coalesced follow-up run to settle",
        || {
            app.drain_project_check();
            app.project_check.is_none()
        },
    );
    let calls = std::fs::read_to_string(root.join("calls.log")).unwrap();
    assert_eq!(
        calls.lines().count(),
        2,
        "three overlapping saves must coalesce into one follow-up run"
    );
}

/// #1105: "Check Whole Project" asked for while an unasked `auto` run is
/// still counting an over-cap workspace is not lost. The unasked run
/// declines as before, then the asked-for check runs, since the cap only
/// governs unasked runs, and reports its verdict.
#[cfg(unix)]
#[test]
fn a_check_asked_for_during_a_declining_auto_run_still_runs() {
    use crate::widgets::command_palette::Command;
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("node_modules/.bin")).unwrap();
    std::fs::write(root.join("tsconfig.json"), r#"{ "include": ["src"] }"#).unwrap();
    std::fs::write(root.join("src/app.ts"), "export const x: number = BAD;\n").unwrap();
    let tsc = root.join("node_modules/.bin/tsc");
    std::fs::write(
        &tsc,
        "#!/bin/sh\n\
         echo run >> calls.log\n\
         echo 'src/app.ts(1,26): error TS2304: Cannot find name BAD.'\n\
         exit 2\n",
    )
    .unwrap();
    std::fs::set_permissions(&tsc, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut app = App::new(root.to_path_buf()).unwrap();
    app.problems_project_scope = String::from("auto");
    app.arm_startup_project_check();
    app.project_check_auto_limit = 1;
    app.tick_auto_project_check_at(std::time::Instant::now() + std::time::Duration::from_secs(2));
    assert!(
        app.project_check.is_some(),
        "the unasked startup run is in flight"
    );
    app.run_command(Command::ProblemsCheckProject);
    assert_eq!(app.status, "A whole-project check is already running");

    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "the asked-for check to run after the unasked one declined",
        || {
            app.sync_explorer_panels();
            app.project_check.is_none() && root.join("calls.log").exists()
        },
    );
    let calls = std::fs::read_to_string(root.join("calls.log")).unwrap();
    assert_eq!(calls.lines().count(), 1, "tsc ran once: the asked-for run");
    assert!(app.project_check_auto_too_large, "the unasked run declined");
    assert_eq!(app.problems.total_count(), 1);
    assert!(
        app.status.starts_with("Whole-project check: 1 problem"),
        "the asked-for check reports: {:?}",
        app.status
    );
}

/// #1105: opening a workspace reads nothing for the automatic check: it is
/// armed whether or not a `tsconfig.json` is there, and its own thread looks
/// once it is due. Without one it runs no checker and says nothing; one
/// written after opening is found by that thread.
#[cfg(unix)]
#[test]
fn the_startup_check_looks_for_tsconfig_on_its_own_thread() {
    use std::os::unix::fs::PermissionsExt as _;

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("node_modules/.bin")).unwrap();
    std::fs::write(root.join("src/app.ts"), "export const x: number = BAD;\n").unwrap();
    let tsc = root.join("node_modules/.bin/tsc");
    std::fs::write(
        &tsc,
        "#!/bin/sh\n\
         echo run >> calls.log\n\
         echo 'src/app.ts(1,26): error TS2304: Cannot find name BAD.'\n\
         exit 2\n",
    )
    .unwrap();
    std::fs::set_permissions(&tsc, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut app = App::new(root.to_path_buf()).unwrap();
    assert!(App::startup_project_check_due("").is_none());
    assert!(App::startup_project_check_due("unknown").is_none());
    app.problems_project_scope = String::from("auto");
    app.arm_startup_project_check();
    assert!(
        app.project_check_auto_due.is_some(),
        "armed without looking for a tsconfig.json"
    );
    let status = app.status.clone();
    app.tick_auto_project_check_at(std::time::Instant::now() + std::time::Duration::from_secs(2));
    assert!(app.project_check.is_some(), "the thread does the looking");
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "the check with nothing to check to settle",
        || {
            app.drain_project_check();
            app.project_check.is_none()
        },
    );
    assert!(!root.join("calls.log").exists(), "no tsconfig.json, no tsc");
    assert_eq!(app.problems.total_count(), 0);
    assert_eq!(
        app.status, status,
        "an unasked check with nothing to do is quiet"
    );

    // A tsconfig.json written after opening is found when a save re-arms it.
    std::fs::write(root.join("tsconfig.json"), r#"{ "include": ["src"] }"#).unwrap();
    app.note_saved_file_for_project_check(&root.join("tsconfig.json"));
    app.tick_auto_project_check_at(std::time::Instant::now() + std::time::Duration::from_secs(2));
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(5),
        "the check of the new tsconfig.json to settle",
        || {
            app.drain_project_check();
            app.project_check.is_none() && root.join("calls.log").exists()
        },
    );
    assert_eq!(app.problems.total_count(), 1);
}

/// #1013: Problems: Check Whole Project recognises Python (`pyproject.toml` /
/// `ruff.toml` / `setup.cfg`), Rust (`Cargo.toml`), Go (`go.mod`), and ESLint
/// (`package.json` with `eslint` dep or eslint config) workspaces, runs all
/// matching checkers, scans stderr as well as stdout, and reports per tool.
#[cfg(unix)]
#[test]
fn whole_project_check_supports_python_rust_go_eslint_and_multi_tool_reporting() {
    use std::os::unix::fs::PermissionsExt as _;

    // 1. Marker detection for Rust, Go, and ESLint workspaces.
    let rust_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        rust_dir.path().join("Cargo.toml"),
        "[package]\nname=\"d\"\n",
    )
    .unwrap();
    let Some(crate::app::ProjectCheck::Run(rust_tools)) =
        App::project_check_command(rust_dir.path())
    else {
        panic!("Cargo.toml must resolve to a cargo check run");
    };
    assert_eq!(rust_tools.len(), 1);
    assert_eq!(rust_tools[0].label, "cargo");
    assert_eq!(
        rust_tools[0].commands[0].1,
        vec!["check", "--workspace", "--message-format=short"]
    );

    let go_dir = tempfile::tempdir().unwrap();
    std::fs::write(go_dir.path().join("go.mod"), "module example.com/d\n").unwrap();
    let Some(crate::app::ProjectCheck::Run(go_tools)) = App::project_check_command(go_dir.path())
    else {
        panic!("go.mod must resolve to go vet");
    };
    assert_eq!(go_tools.len(), 1);
    assert_eq!(go_tools[0].label, "go");
    assert_eq!(go_tools[0].commands[0].1, vec!["vet", "./..."]);

    // Plain package.json without eslint must not falsely trigger ESLint.
    let plain_js = tempfile::tempdir().unwrap();
    std::fs::write(plain_js.path().join("package.json"), r#"{"name":"x"}"#).unwrap();
    assert!(App::project_check_command(plain_js.path()).is_none());

    // package.json with eslint in devDependencies triggers ESLint.
    let eslint_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        eslint_dir.path().join("package.json"),
        r#"{"devDependencies":{"eslint":"^9.0.0"}}"#,
    )
    .unwrap();
    let Some(crate::app::ProjectCheck::Run(eslint_tools)) =
        App::project_check_command(eslint_dir.path())
    else {
        panic!("package.json with eslint must resolve to eslint");
    };
    assert_eq!(eslint_tools.len(), 1);
    assert_eq!(eslint_tools[0].label, "eslint");

    // 2. End-to-end Python workspace with both `.venv/bin/ruff` and `.venv/bin/ty`:
    // both tools run and report per-tool counts into PROBLEMS.
    let py_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        py_dir.path().join("pyproject.toml"),
        "[project]\nname='p'\n",
    )
    .unwrap();
    std::fs::write(py_dir.path().join("app.py"), "import os\nx: int = 'bad'\n").unwrap();
    std::fs::write(py_dir.path().join("broken.py"), "def f(\n").unwrap();
    let venv_bin = py_dir.path().join(".venv/bin");
    std::fs::create_dir_all(&venv_bin).unwrap();
    std::fs::write(
        venv_bin.join("ruff"),
        "#!/bin/sh\ncase \" $* \" in *\" --no-fix \"*) ;; *) echo \"missing --no-fix\" >&2; exit 2;; esac\ncase \" $* \" in *\" --no-fix-only \"*) ;; *) echo \"missing --no-fix-only\" >&2; exit 2;; esac\necho \"app.py:1:8: F401 [*] 'os' imported but unused\"\necho \"broken.py:2:1: invalid-syntax: unexpected EOF while parsing\"\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(
        venv_bin.join("ruff"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    std::fs::write(
        venv_bin.join("ty"),
        "#!/bin/sh\necho \"app.py:2:10: error[invalid-assignment] Object of type 'str' is not assignable to 'int'\"\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(venv_bin.join("ty"), std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut app = App::new(py_dir.path().to_path_buf()).unwrap();
    app.run_command(crate::widgets::command_palette::Command::ProblemsCheckProject);
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(15),
        "python multi-tool whole-project check",
        || {
            app.drain_project_check();
            app.project_check.is_none()
        },
    );
    assert_eq!(
        app.status,
        "Whole-project check: 3 problems (ruff: 2, ty: 1)"
    );
    assert_eq!(app.project_check_count(), 3);
    assert_eq!(app.problems.total_count(), 3);

    // 3. Stderr diagnostics (`cargo check --message-format=short` and `go vet`)
    // are scanned and merged cleanly, and a failing companion tool never reads clean.
    let multi_dir = tempfile::tempdir().unwrap();
    std::fs::write(multi_dir.path().join("main.go"), "package main\n").unwrap();
    std::fs::create_dir_all(multi_dir.path().join("src")).unwrap();
    std::fs::write(multi_dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    let mut multi_app = App::new(multi_dir.path().to_path_buf()).unwrap();
    multi_app.finish_project_check_tools_for_test(
        multi_dir.path(),
        vec![
            (
                "cargo",
                "",
                "src/main.rs:1:11: error[E0308]: mismatched types\n",
                false,
            ),
            (
                "go",
                "",
                "./main.go:1:1: fmt.Printf format %d has arg s of wrong type string\n",
                false,
            ),
        ],
    );
    assert_eq!(
        multi_app.status,
        "Whole-project check: 2 problems (cargo: 1, go: 1)"
    );
    assert_eq!(multi_app.problems.total_count(), 2);

    assert!(multi_app.problems.workspace_reported);
    // An automatic TypeScript refresh owns only TypeScript's slice.
    multi_app.apply_project_check_results(multi_dir.path(), Vec::new(), false);
    assert_eq!(multi_app.project_check_count(), 2);
    assert_eq!(multi_app.problems.total_count(), 2);

    // Clean tool + failing tool with 0 total problems must not claim "no problems".
    multi_app.finish_project_check_tools_for_test(
        multi_dir.path(),
        vec![
            ("ruff", "", "", true),
            ("ty", "", "error: invalid ty.toml\n", false),
        ],
    );
    assert_eq!(
        multi_app.status,
        "Whole-project check finished with errors (ruff: 0, ty: failed)"
    );
    assert!(!multi_app.problems.workspace_reported);
    multi_app.finish_project_check_tools_for_test(
        multi_dir.path(),
        vec![("ruff", "", "", true), ("ty", "", "", true)],
    );
    assert!(multi_app.problems.workspace_reported);
    multi_app.forget_build_problems();
    assert!(!multi_app.problems.workspace_reported);
}

#[test]
fn toggling_problems_scope_reconfigures_ty_without_writing_a_user_override() {
    let root = tempfile::tempdir().unwrap();
    let mut app = App::new(root.path().to_path_buf()).unwrap();
    app.problems.scope = crate::widgets::problems::ProblemScope::OpenFiles;
    app.lsp.settings = Default::default();
    assert!(!app.scoped_lsp_settings().contains_key("ty"));
    app.run_command(crate::widgets::command_palette::Command::ProblemsToggleScope);
    assert_eq!(
        app.scoped_lsp_settings()["ty"]["ty"]["diagnosticMode"],
        "workspace"
    );
    app.run_command(crate::widgets::command_palette::Command::ProblemsToggleScope);
    assert!(!app.scoped_lsp_settings().contains_key("ty"));
    assert!(app.lsp.settings.is_empty());
}
