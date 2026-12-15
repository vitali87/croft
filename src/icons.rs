use ratatui::style::Color;

use crate::lsp::manager::OutlineKind;

pub struct Icon {
    pub glyph: char,
    pub color: Color,
}

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::Rgb(r, g, b)
}

pub const FOLDER_CLOSED: Icon = Icon {
    glyph: '\u{ea83}',
    color: rgb(0xdc, 0xb6, 0x7a),
};
pub const FOLDER_OPEN: Icon = Icon {
    glyph: '\u{eaf7}',
    color: rgb(0xdc, 0xb6, 0x7a),
};
pub const DEFAULT_FILE: Icon = Icon {
    glyph: '\u{ea7b}',
    color: rgb(0xcc, 0xcc, 0xcc),
};
pub const CHEVRON_CLOSED: char = '▸';
pub const CHEVRON_OPEN: char = '▾';

/// Codicon glyph for the Explorer entry in the activity bar (multi-page
/// stack). Verified against Nerd Font cmap; do NOT use U+EAEB which is
/// `cod-file_pdf` and renders the literal "PDF" document.
pub const ACTIVITY_EXPLORER: char = '\u{eaf0}';
pub const ACTIVITY_SEARCH: char = '\u{ea6d}';
pub const ACTIVITY_REMOTE: char = '\u{eb39}';
/// Codicon `source-control` — the Y-fork glyph with three nodes that
/// VS Code uses for its Source Control activity-bar entry. Verified
/// against the upstream codicon mapping.json AND the Nerd Fonts CSS
/// (`.nf-cod-source_control`) on 2026-05-09: both pin source-control to
/// **U+EA68**. The earlier U+EB14 was a mis-pin — that codepoint is
/// `cod-link-external` (the share-arrow), which is what the user spotted
/// rendering on the source-control branch row.
pub const ACTIVITY_SOURCE_CONTROL: char = '\u{ea68}';
/// Codicon `debug-alt` — the bug + play-triangle glyph VS Code uses for
/// its Run and Debug activity-bar entry. Verified against the upstream
/// codicon mapping.json AND the Nerd Fonts CSS (.nf-cod-debug_alt). Do
/// NOT use U+EAD8 (cod-debug, just the bug) or U+EB2C (cod-play, just
/// the triangle): both lose half the silhouette.
pub const ACTIVITY_RUN_DEBUG: char = '\u{eb91}';
/// Codicon `extensions` — the four-squares-with-one-detached glyph VS Code
/// uses for its Extensions activity-bar entry. Verified on 2026-06-20 against
/// the upstream codicon `mapping.json`: `extensions` is decimal **60134**
/// (U+EAE6). Cross-checked against three siblings already in this file that
/// match the same source (`source-control`=60008=U+EA68, `files`=60144=U+EAF0,
/// `debug-alt`=60305=U+EB91), confirming Nerd Fonts preserve codicon codepoints.
pub const ACTIVITY_EXTENSIONS: char = '\u{eae6}';
/// Codicon `beaker` — the flask glyph VS Code uses for its Testing activity-bar
/// entry. Verified 2026-06-30 against the upstream codicon `mapping.json`:
/// `beaker` is decimal 60025 (U+EA79).
pub const ACTIVITY_TESTING: char = '\u{ea79}';
/// CodeQL (#578). No codicon draws "QL", and the image path rasterises
/// `assets/icons/ql.svg`; the glyph fallback is the letter itself.
pub const ACTIVITY_CODEQL: char = 'Q';
/// Codicon `replace-all` — the two-line "find & replace, all" glyph VS Code
/// shows beside the Replace input in its Search sidebar. Verified on
/// 2026-06-19 against the upstream codicon `mapping.json`: replace-all is
/// **U+EB3C** (decimal 60220). Do NOT confuse with `replace` (U+EB3D), the
/// single-replace glyph used on each result row.
pub const SEARCH_REPLACE_ALL: char = '\u{eb3c}';
/// Codicon `replace` — single find-&-replace glyph. U+EB3D (decimal 60221).
pub const SEARCH_REPLACE: char = '\u{eb3d}';
/// Codicon `ellipsis` — the "..." toggle VS Code uses to expand the
/// "files to include" / "files to exclude" rows. U+EA7C (decimal 60028).
pub const SEARCH_ELLIPSIS: char = '\u{ea7c}';
/// Codicon `refresh` — the circular-arrow glyph VS Code paints on the
/// SEARCH header's "Refresh" action (re-run the current query). Verified on
/// 2026-06-19 against the upstream codicon `mapping.json`: refresh = **U+EB37**
/// (decimal 60215).
pub const SEARCH_REFRESH: char = '\u{eb37}';
/// Codicon `clear-all` — the stacked-lines-with-x glyph VS Code paints on the
/// SEARCH header's "Clear Search Results" action. Verified on 2026-06-19
/// against the upstream codicon `mapping.json`: clear-all = **U+EABF**
/// (decimal 60095). Do NOT use U+EB80 (a popular but wrong value floated by
/// secondary sources); that codepoint is not clear-all in the upstream map.
pub const SEARCH_CLEAR_ALL: char = '\u{eabf}';

/// Codicon `gear` (a.k.a. `settings-gear`) — the cogwheel VS Code uses for
/// its bottom-left "Manage" button. Verified against the Nerd Fonts CSS
/// (`.nf-cod-gear`) which pins it to **U+EB51**. Glyph-fallback only; the
/// image path rasterises `assets/icons/settings_gear.svg` instead.
pub const ACTIVITY_SETTINGS: char = '\u{eb51}';

/// Codicon `heart` — the sponsor button above the gear (#1940). Verified on
/// 2026-10-26 against the upstream codicon `mapping.json` (`heart` is decimal
/// 60165) and the Nerd Fonts `glyphnames.json` (`cod-heart`): both pin it to
/// **U+EB05**. Not `heart-filled` (U+EC04), which older Nerd Fonts lack.
/// Glyph-fallback only; the image path rasterises `assets/icons/heart.svg`.
pub const ACTIVITY_SPONSOR: char = '\u{eb05}';

/// The Customize Layout toolbar (top-right of the editor tab strip and the
/// welcome screen) — croft's analog of VS Code's title-bar layout controls.
/// These are the *actual* VS Code codicons (VS Code's own title-bar icons), so
/// the toolbar is visually identical to VS Code's. Codepoints verified on
/// 2026-06-28 against the upstream codicon `mapping.json`
/// (`layout-sidebar-left` 60403, `layout-sidebar-left-off` 60418,
/// `layout-panel` 60402, `layout-panel-off` 60417, `layout` 60395); the Nerd
/// Font preserves the codicon PUA block, so the same codepoints render in the
/// terminal exactly like the activity-bar glyph fallback and Outline symbols.
/// The glyph shape itself shows the on/off state, matching VS Code.
pub const LAYOUT_SIDEBAR_ON: char = '\u{ebf3}';
pub const LAYOUT_SIDEBAR_OFF: char = '\u{ec02}';
pub const LAYOUT_PANEL_ON: char = '\u{ebf2}';
pub const LAYOUT_PANEL_OFF: char = '\u{ec01}';
pub const LAYOUT_CUSTOMIZE: char = '\u{ebeb}';

/// Codicon + colour for an Outline symbol, mirroring VS Code's `symbol-*`
/// glyphs and `symbolIcon.*Foreground` theme colours. Codepoints verified on
/// 2026-06-18 against the upstream codicon `mapping.json`; the Nerd Font
/// preserves the codicon PUA block, so the same codepoints render in iTerm2.
/// Three colour families match VS Code dark: callables purple, types orange,
/// data blue; everything structural falls back to the default text grey.
pub fn for_outline_kind(kind: OutlineKind) -> Icon {
    const PURPLE: Color = rgb(0xB1, 0x80, 0xD7); // methods / functions / events
    const ORANGE: Color = rgb(0xEE, 0x9D, 0x28); // classes / enums
    const BLUE: Color = rgb(0x75, 0xBE, 0xFF); // fields / variables / interfaces
    const GREY: Color = rgb(0xCC, 0xCC, 0xCC); // modules / literals / fallback
    let (glyph, color) = match kind {
        OutlineKind::Method | OutlineKind::Function | OutlineKind::Constructor => {
            ('\u{ea8c}', PURPLE)
        }
        OutlineKind::Event => ('\u{ea86}', PURPLE),
        OutlineKind::Operator => ('\u{eb64}', PURPLE),
        OutlineKind::Class => ('\u{eb5b}', ORANGE),
        OutlineKind::Enum => ('\u{ea95}', ORANGE),
        OutlineKind::Interface => ('\u{eb61}', BLUE),
        OutlineKind::Field => ('\u{eb5f}', BLUE),
        OutlineKind::Variable => ('\u{ea88}', BLUE),
        OutlineKind::Constant => ('\u{eb5d}', BLUE),
        OutlineKind::Property => ('\u{eb65}', BLUE),
        OutlineKind::EnumMember => ('\u{eb5e}', BLUE),
        OutlineKind::TypeParameter => ('\u{ea92}', BLUE),
        OutlineKind::Struct => ('\u{ea91}', ORANGE),
        OutlineKind::Module | OutlineKind::Namespace | OutlineKind::Package => ('\u{ea8b}', GREY),
        OutlineKind::Object => ('\u{ea8b}', GREY),
        OutlineKind::Key => ('\u{ea93}', GREY),
        OutlineKind::String => ('\u{eb8d}', GREY),
        OutlineKind::Number => ('\u{ea90}', GREY),
        OutlineKind::Boolean | OutlineKind::Null => ('\u{ea8f}', GREY),
        OutlineKind::Array => ('\u{ea8a}', GREY),
        OutlineKind::File => ('\u{eb60}', GREY),
    };
    Icon { glyph, color }
}

/// ASCII-lowercases `s` into `buf` on the stack, returning `None` if `s` is
/// longer than `buf` (no known icon filename or extension exceeds 24 bytes).
fn ascii_lower_stack<'a>(s: &str, buf: &'a mut [u8; 24]) -> Option<&'a str> {
    if s.len() > buf.len() {
        return None;
    }
    for (dst, &src) in buf.iter_mut().zip(s.as_bytes()) {
        *dst = src.to_ascii_lowercase();
    }
    // SAFETY: ASCII case-folding only alters 0x41..=0x5A to 0x61..=0x7A,
    // preserving UTF-8 validity.
    Some(unsafe { std::str::from_utf8_unchecked(&buf[..s.len()]) })
}

pub fn for_path(name: &str, suffix: &str) -> Icon {
    let mut stack = [0u8; 24];
    if let Some(n) = ascii_lower_stack(name, &mut stack)
        && let Some(i) = name_icon(n)
    {
        return i;
    }
    ascii_lower_stack(suffix, &mut stack)
        .and_then(ext_icon)
        .unwrap_or(DEFAULT_FILE)
}

fn name_icon(n: &str) -> Option<Icon> {
    let i = |g, r, gr, b| Icon {
        glyph: g,
        color: rgb(r, gr, b),
    };
    Some(match n {
        // fa-git_alt official Git logo (red)
        ".gitignore" | ".gitattributes" | ".gitmodules" => i('\u{f841}', 0xe8, 0x27, 0x4b),
        ".python-version" | "pyproject.toml" => i('\u{e235}', 0x35, 0x72, 0xa5),
        "uv.lock" | "poetry.lock" | "package-lock.json" => i('\u{ea75}', 0x51, 0x9a, 0xba),
        "package.json" => i('\u{ed0d}', 0xcb, 0xcb, 0x41),
        "tsconfig.json" => i('\u{e628}', 0x51, 0x9a, 0xba),
        // cod-package, the build/recipe metaphor reads better than a shield
        "dockerfile" | ".dockerignore" => i('\u{eb29}', 0x38, 0x4d, 0x54),
        // cod-tools (wrench + screwdriver)
        "makefile" => i('\u{eb6d}', 0xcc, 0x3e, 0x44),
        "readme.md" => i('\u{f48a}', 0x51, 0x9a, 0xba),
        "license" => i('\u{eb12}', 0xcc, 0xcc, 0xcc),
        // cod-settings_gear; better than a solid dot
        ".env" => i('\u{eb51}', 0xfa, 0xf7, 0x43),
        _ => return None,
    })
}

fn ext_icon(s: &str) -> Option<Icon> {
    let i = |g, r, gr, b| Icon {
        glyph: g,
        color: rgb(r, gr, b),
    };
    Some(match s {
        ".py" | ".pyi" | ".pyc" | ".ipynb" => i('\u{e235}', 0x35, 0x72, 0xa5),
        ".js" | ".mjs" | ".cjs" => i('\u{e74e}', 0xcb, 0xcb, 0x41),
        ".jsx" | ".tsx" => i('\u{e7ba}', 0x51, 0x9a, 0xba),
        ".ts" | ".mts" | ".cts" => i('\u{e628}', 0x51, 0x9a, 0xba),
        ".html" | ".htm" => i('\u{e736}', 0xe4, 0x4d, 0x26),
        ".css" | ".tcss" => i('\u{e749}', 0x42, 0xa5, 0xf5),
        ".scss" | ".sass" => i('\u{e603}', 0xcc, 0x66, 0x99),
        ".json" | ".jsonc" => i('\u{ed0d}', 0xcb, 0xcb, 0x41),
        ".md" | ".markdown" => i('\u{f48a}', 0x51, 0x9a, 0xba),
        ".yaml" | ".yml" => i('\u{e6a8}', 0xcb, 0x17, 0x1e),
        ".toml" => i('\u{e6b2}', 0x9c, 0x42, 0x21),
        // cod-table — closest in-font match for a database/sql file
        ".sql" => i('\u{ebb7}', 0xda, 0xd8, 0xd8),
        ".sh" | ".bash" | ".zsh" | ".fish" => i('\u{ebca}', 0x4d, 0x5a, 0x5e),
        ".go" => i('\u{e627}', 0x51, 0x9a, 0xba),
        ".rs" => i('\u{e7a8}', 0xde, 0xa5, 0x84),
        ".java" => i('\u{e738}', 0xcc, 0x3e, 0x44),
        ".kt" | ".kts" => i('\u{e634}', 0x7f, 0x52, 0xff),
        ".c" => i('\u{e61e}', 0x59, 0x9e, 0xff),
        ".h" => i('\u{e61e}', 0xa0, 0x74, 0xc4),
        ".cpp" => i('\u{e61d}', 0x51, 0x9a, 0xba),
        ".hpp" => i('\u{e61d}', 0xa0, 0x74, 0xc4),
        ".cs" => i('\u{e648}', 0x59, 0x67, 0x06),
        ".rb" => i('\u{e739}', 0xcc, 0x34, 0x2d),
        ".php" => i('\u{e73d}', 0xa0, 0x74, 0xc4),
        ".swift" => i('\u{e755}', 0xe3, 0x79, 0x33),
        ".lua" => i('\u{e620}', 0x00, 0x00, 0x80),
        // cod-database: a CodeQL query runs against a database (#578). The
        // tree draws glyphs, so the activity bar's `ql.svg` cannot serve here.
        ".ql" | ".qll" => i('\u{eace}', 0x51, 0x9a, 0xba),
        ".vim" => i('\u{e7c5}', 0x01, 0x98, 0x33),
        ".xml" => i('\u{eabe}', 0xe3, 0x79, 0x33),
        ".svg" => i('\u{eabe}', 0xff, 0xb1, 0x3b),
        // cod-file_media (NOT cod-mail U+EB1C, which is an envelope)
        ".png" | ".jpg" | ".jpeg" | ".gif" | ".webp" | ".bmp" | ".ico" | ".tif" | ".tiff" => {
            i('\u{eaea}', 0xa0, 0x74, 0xc4)
        }
        ".pdf" => i('\u{eaeb}', 0xb3, 0x0b, 0x00),
        // cod-file_zip (NOT cod-filter U+EAF1, which is a funnel)
        ".zip" | ".tar" | ".gz" => i('\u{eaef}', 0xcc, 0xa7, 0x00),
        ".lock" => i('\u{ea75}', 0x51, 0x9a, 0xba),
        // cod-output (NOT cod-mention U+EB1F, which is the @ glyph)
        ".log" => i('\u{eb9d}', 0xda, 0xd8, 0xd8),
        ".txt" => i('\u{f15c}', 0xcc, 0xcc, 0xcc),
        // cod-table (NOT cod-triangle_down U+EB6E)
        ".csv" | ".tsv" => i('\u{ebb7}', 0x7c, 0xb3, 0x42),
        // Microsoft Excel green (#107c41) for .xlsx/.xls/.xlsb so the
        // explorer reads spreadsheet-at-a-glance the same way the editor's
        // sheet-preview pane does.
        ".xlsx" | ".xls" | ".xlsb" => i('\u{ebb7}', 0x10, 0x7c, 0x41),
        // LibreOffice Calc green for OpenDocument Spreadsheets.
        ".ods" => i('\u{ebb7}', 0x18, 0xa3, 0x03),
        ".env" => i('\u{eb51}', 0xfa, 0xf7, 0x43),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Codicon constants stay pinned to their verified Nerd Font / upstream
    /// codicon codepoints, and open/closed folder icons share one colour.
    #[test]
    fn codicon_constants_match_upstream_codepoints() {
        let cases = [
            ("DEFAULT_FILE (cod-file)", DEFAULT_FILE.glyph, '\u{ea7b}'),
            (
                "FOLDER_CLOSED (cod-folder)",
                FOLDER_CLOSED.glyph,
                '\u{ea83}',
            ),
            (
                "FOLDER_OPEN (cod-folder-opened)",
                FOLDER_OPEN.glyph,
                '\u{eaf7}',
            ),
            (
                "ACTIVITY_EXPLORER (cod-files)",
                ACTIVITY_EXPLORER,
                '\u{eaf0}',
            ),
            ("ACTIVITY_SEARCH (cod-search)", ACTIVITY_SEARCH, '\u{ea6d}'),
            (
                "ACTIVITY_REMOTE (cod-remote-explorer)",
                ACTIVITY_REMOTE,
                '\u{eb39}',
            ),
            (
                "ACTIVITY_SOURCE_CONTROL (cod-source-control)",
                ACTIVITY_SOURCE_CONTROL,
                '\u{ea68}',
            ),
            (
                "ACTIVITY_RUN_DEBUG (cod-debug-alt)",
                ACTIVITY_RUN_DEBUG,
                '\u{eb91}',
            ),
            (
                "SEARCH_REPLACE_ALL (cod-replace-all)",
                SEARCH_REPLACE_ALL,
                '\u{eb3c}',
            ),
            ("SEARCH_REPLACE (cod-replace)", SEARCH_REPLACE, '\u{eb3d}'),
            (
                "SEARCH_ELLIPSIS (cod-ellipsis)",
                SEARCH_ELLIPSIS,
                '\u{ea7c}',
            ),
            ("SEARCH_REFRESH (cod-refresh)", SEARCH_REFRESH, '\u{eb37}'),
            (
                "SEARCH_CLEAR_ALL (cod-clear-all)",
                SEARCH_CLEAR_ALL,
                '\u{eabf}',
            ),
        ];
        for (label, got, want) in cases {
            assert_eq!(got, want, "{label}");
        }
        assert_eq!(FOLDER_OPEN.color, FOLDER_CLOSED.color);
    }

    /// `for_path` maps known filenames and extensions (including `#1162`
    /// `.mts`/`.cts` and `#578` `.ql`/`.qll`) to their verified glyphs and colours.
    #[test]
    fn for_path_maps_known_filenames_and_extensions() {
        let cases = [
            ("notes.txt", ".txt", '\u{f15c}', rgb(0xcc, 0xcc, 0xcc)),
            ("hello.py", ".py", '\u{e235}', rgb(0x35, 0x72, 0xa5)),
            ("mod.ts", ".ts", '\u{e628}', rgb(0x51, 0x9a, 0xba)),
            ("mod.mts", ".mts", '\u{e628}', rgb(0x51, 0x9a, 0xba)),
            ("mod.cts", ".cts", '\u{e628}', rgb(0x51, 0x9a, 0xba)),
            ("config.json", ".json", '\u{ed0d}', rgb(0xcb, 0xcb, 0x41)),
            ("q.ql", ".ql", '\u{eace}', rgb(0x51, 0x9a, 0xba)),
            ("lib.qll", ".qll", '\u{eace}', rgb(0x51, 0x9a, 0xba)),
            ("foo.zip", ".zip", '\u{eaef}', rgb(0xcc, 0xa7, 0x00)),
            ("logo.png", ".png", '\u{eaea}', rgb(0xa0, 0x74, 0xc4)),
            ("logo.bmp", ".bmp", '\u{eaea}', rgb(0xa0, 0x74, 0xc4)),
            ("debug.log", ".log", '\u{eb9d}', rgb(0xda, 0xd8, 0xd8)),
            ("data.csv", ".csv", '\u{ebb7}', rgb(0x7c, 0xb3, 0x42)),
            ("data.xlsx", ".xlsx", '\u{ebb7}', rgb(0x10, 0x7c, 0x41)),
            ("legacy.xls", ".xls", '\u{ebb7}', rgb(0x10, 0x7c, 0x41)),
            ("binary.xlsb", ".xlsb", '\u{ebb7}', rgb(0x10, 0x7c, 0x41)),
            ("data.ods", ".ods", '\u{ebb7}', rgb(0x18, 0xa3, 0x03)),
            ("query.sql", ".sql", '\u{ebb7}', rgb(0xda, 0xd8, 0xd8)),
            ("makefile", "", '\u{eb6d}', rgb(0xcc, 0x3e, 0x44)),
            (".env", "", '\u{eb51}', rgb(0xfa, 0xf7, 0x43)),
            ("dockerfile", "", '\u{eb29}', rgb(0x38, 0x4d, 0x54)),
            (".gitignore", "", '\u{f841}', rgb(0xe8, 0x27, 0x4b)),
        ];
        for (name, suffix, want_glyph, want_color) in cases {
            let icon = for_path(name, suffix);
            assert_eq!(
                (icon.glyph, icon.color),
                (want_glyph, want_color),
                "{name} ({suffix})"
            );
        }
    }

    /// `for_path` prefers exact filenames over extensions, matches ASCII
    /// case-insensitively, and falls back to `DEFAULT_FILE` for unknown or
    /// overlong names.
    #[test]
    fn for_path_precedence_case_folding_and_default_fallback() {
        // Specific filename overrides its generic extension.
        let generic_toml = for_path("config.toml", ".toml");
        let pyproject = for_path("pyproject.toml", ".toml");
        assert_eq!(pyproject.color, rgb(0x35, 0x72, 0xa5));
        assert_eq!(generic_toml.color, rgb(0x9c, 0x42, 0x21));

        // Case-insensitive extension and filename matching.
        let rs_lower = for_path("file.rs", ".rs");
        let rs_upper = for_path("FILE.RS", ".RS");
        assert_eq!(
            (rs_lower.glyph, rs_lower.color),
            (rs_upper.glyph, rs_upper.color)
        );
        let docker_lower = for_path("dockerfile", "");
        let docker_upper = for_path("Dockerfile", "");
        assert_eq!(docker_lower.color, docker_upper.color);
        assert_eq!(docker_lower.color, rgb(0x38, 0x4d, 0x54));

        // Unknown and >24-byte names/extensions fall back to DEFAULT_FILE.
        for (name, suffix) in [
            ("weird.xyz123", ".xyz123"),
            (
                "filename_longer_than_twenty_four_bytes.xyz",
                ".overlong_extension_beyond_24",
            ),
        ] {
            let icon = for_path(name, suffix);
            assert_eq!(
                (icon.glyph, icon.color),
                (DEFAULT_FILE.glyph, DEFAULT_FILE.color),
                "{name}"
            );
        }
    }
}
