//! A small, dependency-free Markdown linter (VS Code has no bundled
//! Markdown linter of its own; `davidanson.vscode-markdownlint` is the
//! popular third-party extension — see `src/vscode_extensions.rs`). Runs
//! entirely on the buffer text, no LSP server required, so it works the
//! moment a `.md` file is opened.
//!
//! Deliberately covers a handful of the most common `markdownlint` rules
//! rather than the whole rule set, chosen for a very low false-positive
//! rate: multiple top-level headings, no space after a heading's `#`,
//! trailing whitespace, and runs of blank lines.
//!
//! The bundled rumdl server (#851) implements markdownlint's whole rule set,
//! these four included, so this lint stands down for each file rumdl reports
//! on. It remains the fallback where rumdl could not be installed, and for
//! a file rumdl does not see.

use crate::lsp::manager::{Diagnostic, DiagnosticSeverity};

/// The bundled language server whose rules include every one of these
/// (#851). For a file it reports on, the app withdraws this lint rather
/// than report each violation twice.
pub const SUPERSEDED_BY: &str = "rumdl";

/// Lints Markdown `text` and returns one diagnostic per violation, in
/// document order. `start_line`/`end_line` are 0-based, matching the LSP
/// convention `crate::lsp::manager::Diagnostic` already uses everywhere
/// else, so these diagnostics splice into the same per-line decode path
/// (`Editor::apply_diagnostics`) as a real language server's.
pub fn lint(text: &str) -> Vec<Diagnostic> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = Vec::new();
    let mut seen_h1 = false;
    let mut blank_run_start: Option<usize> = None;

    let mut in_fence: Option<(char, usize)> = None;

    for (i, line) in lines.iter().enumerate() {
        // A fenced block's contents are literal, so no heading rule applies
        // inside one: `#NoSpace` in a shell snippet is a comment and a
        // `# Title` in a Markdown example is not this document's heading.
        // The closing fence must use the same character AND be at least as
        // long as the opener, which is what lets a ```` ```` ```` block quote
        // a ``` one. Binding the opener's length and discarding it let a
        // 3-tick line close a 4-tick fence, so the real close re-opened a
        // fence that swallowed the rest of the document.
        let fence_indent = line.len() - line.trim_start().len();
        let fence = if fence_indent <= 3 {
            let t = line.trim_start();
            let c = t.chars().next().filter(|&c| c == '`' || c == '~');
            c.map(|c| (c, t.chars().take_while(|&x| x == c).count()))
                .filter(|&(_, n)| n >= 3)
                .map(|(c, n)| (c, n, &t[n..]))
        } else {
            None
        };
        let is_fence_line = match (in_fence, fence) {
            // A backtick fence's info string cannot hold a backtick, so
            // "```ls``` lists files" is inline code, not an opener.
            (None, Some((c, n, info))) if !(c == '`' && info.contains('`')) => {
                in_fence = Some((c, n));
                true
            }
            // A closer carries nothing after its run: "```js" inside a
            // ``` block is content, not the end of it.
            (Some((oc, on)), Some((c, n, rest)))
                if oc == c && n >= on && rest.trim().is_empty() =>
            {
                in_fence = None;
                true
            }
            _ => false,
        };

        // A fence line is Markdown STRUCTURE, not code content, so MD009
        // applies to it (markdownlint flags a trailing space on a ```sh info
        // string). Only the lines BETWEEN fences are exempt.
        if is_fence_line {
            check_md009(line, i, &mut out);
        }

        // MD012 bookkeeping has to happen for fence lines and in-fence lines
        // alike, before the `continue` below. Skipping it left the blank run
        // open across a whole code block, so ONE blank line before a fence was
        // reported as "multiple consecutive blank lines" - 7 false hits on
        // this repo's own README, 17 on CONTRIBUTING.md.
        //
        // A fence line is a non-blank line, so it closes any open run. Lines
        // INSIDE a fence are content: they neither open nor extend a run,
        // which keeps blank lines in a code block unreported.
        if is_fence_line || in_fence.is_some() {
            if let Some(start) = blank_run_start
                && i - start > 1
            {
                out.push(diag(
                    start + 1,
                    0,
                    0,
                    DiagnosticSeverity::Hint,
                    "MD012: multiple consecutive blank lines",
                ));
            }
            blank_run_start = None;
            continue;
        }

        let trimmed_start = line.trim_start();
        // CommonMark: an ATX heading takes 0-3 leading spaces. Four or more
        // makes the line an indented code block, so `trim_start()` alone
        // linted code as headings.
        let indent = line.len() - trimmed_start.len();
        let heading_hashes = if indent <= 3 {
            trimmed_start.chars().take_while(|&c| c == '#').count()
        } else {
            0
        };

        // MD025: more than one top-level (`# `) heading in a document.
        // CommonMark separates the marker with a space OR a tab.
        if heading_hashes == 1 && trimmed_start[1..].starts_with([' ', '\t']) {
            if seen_h1 {
                out.push(diag(
                    i,
                    0,
                    // `Diagnostic`'s char fields are LSP UTF-16 offsets, which
                    // `Editor::recompute_diagnostic_spans` decodes with
                    // `utf16_to_char_col`. A byte length overshoots the line on
                    // any non-ASCII text.
                    line.encode_utf16().count(),
                    DiagnosticSeverity::Warning,
                    "MD025: multiple top-level headings in the same document",
                ));
            }
            seen_h1 = true;
        }

        // MD018: an ATX heading's `#`s must be followed by a space (`#Heading`
        // is not a heading in CommonMark, a common authoring slip).
        if (1..=6).contains(&heading_hashes) {
            let rest = &trimmed_start[heading_hashes..];
            if !rest.is_empty() && !rest.starts_with([' ', '\t', '#']) {
                // UTF-16 units, as above: the indent is ASCII spaces here,
                // but keeping the same unit everywhere is what stops the next
                // edit reintroducing a byte offset.
                let col = line[..line.len() - trimmed_start.len()]
                    .encode_utf16()
                    .count();
                out.push(diag(
                    i,
                    col,
                    col + heading_hashes,
                    DiagnosticSeverity::Warning,
                    "MD018: no space after '#' in the heading marker",
                ));
            }
        }

        // MD009: trailing whitespace, excluding Markdown's two-space hard
        // line break (exactly two trailing spaces) and blank lines.
        check_md009(line, i, &mut out);

        // MD012: more than one consecutive blank line.
        if line.trim().is_empty() {
            blank_run_start.get_or_insert(i);
        } else {
            if let Some(start) = blank_run_start
                && i - start > 1
            {
                out.push(diag(
                    start + 1,
                    0,
                    0,
                    DiagnosticSeverity::Hint,
                    "MD012: multiple consecutive blank lines",
                ));
            }
            blank_run_start = None;
        }
    }
    if let Some(start) = blank_run_start
        && lines.len().saturating_sub(start) > 1
    {
        out.push(diag(
            start + 1,
            0,
            0,
            DiagnosticSeverity::Hint,
            "MD012: multiple consecutive blank lines",
        ));
    }

    out
}

/// MD009: trailing WHITESPACE, so a tab counts; trimming only `' '` let
/// `foo\t` through. The hard-break exemption is exactly two ASCII spaces -
/// `" \t"` is not a hard break. Shared by the fence path and the ordinary
/// one, because a fence line is structure and markdownlint flags it too.
fn check_md009(line: &str, i: usize, out: &mut Vec<Diagnostic>) {
    let trimmed_end = line.trim_end();
    let trailing = &line[trimmed_end.len()..];
    let hard_break = trailing == "  ";
    if !trailing.is_empty() && !hard_break && !trimmed_end.is_empty() {
        out.push(diag(
            i,
            trimmed_end.encode_utf16().count(),
            line.encode_utf16().count(),
            DiagnosticSeverity::Hint,
            "MD009: trailing whitespace",
        ));
    }
}

fn diag(
    line: usize,
    start_char: usize,
    end_char: usize,
    severity: DiagnosticSeverity,
    message: &str,
) -> Diagnostic {
    Diagnostic {
        start_line: line as u32,
        start_char: start_char as u32,
        end_line: line as u32,
        end_char: end_char as u32,
        severity,
        message: message.to_string(),
        tags: Default::default(),
        code: None,
        origin: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_rule(diags: &[Diagnostic], rule: &str) -> bool {
        diags.iter().any(|d| d.message.contains(rule))
    }

    /// ATX heading rules MD025 (multiple H1s) and MD018 (missing space after `#`),
    /// including CommonMark 0-3 space indentation, tab separators, and UTF-16 spans.
    #[test]
    fn md025_and_md018_heading_rules() {
        let cases = [
            (
                "single H1 + H2",
                "# Title\n\nSome text.\n\n## Subheading\n",
                false,
                false,
            ),
            (
                "second H1",
                "# Title\n\nSome text.\n\n# Another Title\n",
                true,
                false,
            ),
            (
                "missing space after hash",
                "#Title with no space\n",
                false,
                true,
            ),
            (
                "4-space indented code is not a heading",
                "# Title\n\nExample:\n\n    # Title\n    #NoSpace\n",
                false,
                false,
            ),
            (
                "3-space indented heading counts",
                "# Title\n\n   # Second\n",
                true,
                false,
            ),
            (
                "tab separates heading marker",
                "#\tTitle\n\n#\tSecond\n",
                true,
                false,
            ),
        ];
        for (label, text, expect_md025, expect_md018) in cases {
            let diags = lint(text);
            assert_eq!(
                has_rule(&diags, "MD025"),
                expect_md025,
                "{label}: {diags:?}"
            );
            assert_eq!(
                has_rule(&diags, "MD018"),
                expect_md018,
                "{label}: {diags:?}"
            );
        }

        // `Diagnostic` char fields are LSP UTF-16 offsets, not UTF-8 byte lengths.
        let non_ascii = "# Title\n\n# Héllo wörld\n";
        let diags = lint(non_ascii);
        let md025 = diags
            .iter()
            .find(|d| d.message.contains("MD025"))
            .expect("second heading flagged");
        let line = "# Héllo wörld";
        assert_eq!(
            md025.end_char as usize,
            line.encode_utf16().count(),
            "end_char must be UTF-16 units ({}), not bytes ({})",
            line.encode_utf16().count(),
            line.len()
        );
    }

    /// MD009 flags trailing spaces/tabs (including on fence delimiters) while
    /// exempting exact two-space hard breaks and literal code inside fences.
    #[test]
    fn md009_trailing_whitespace_and_hard_breaks() {
        let spaces = lint("trailing spaces here   \nhard break here  \nclean line\n");
        let space_hits: Vec<_> = spaces
            .iter()
            .filter(|d| d.message.contains("MD009"))
            .collect();
        assert_eq!(space_hits.len(), 1, "found: {spaces:?}");
        assert_eq!(space_hits[0].start_line, 0);

        let tabs = lint("hard break  \nnot a break \t\n");
        let tab_hits: Vec<_> = tabs
            .iter()
            .filter(|d| d.message.contains("MD009"))
            .collect();
        assert_eq!(tab_hits.len(), 1, "only the tab line: {tabs:?}");
        assert_eq!(tab_hits[0].start_line, 1);

        let cases = [
            ("trailing tab", "a line ending in a tab\t\n", true),
            ("opening fence info string", "```sh   \nx\n```\n", true),
            ("closing fence", "```\nx\n```   \n", true),
            (
                "code inside fence is literal",
                "```sh\ntrailing spaces are code   \n```\n",
                false,
            ),
        ];
        for (label, text, expect_md009) in cases {
            let diags = lint(text);
            assert_eq!(
                has_rule(&diags, "MD009"),
                expect_md009,
                "{label}: {diags:?}"
            );
        }
    }

    /// MD012 flags consecutive blank lines outside fences (including after a
    /// code block) while allowing single blanks and blanks inside code blocks.
    #[test]
    fn md012_consecutive_blank_lines() {
        let cases = [
            ("multiple blanks", "one\n\n\n\ntwo\n", true),
            ("single blank", "one\n\ntwo\n", false),
            (
                "multiple blanks after fence",
                "# T\n\n```sh\nx\n```\n\n\ntext\n",
                true,
            ),
            (
                "multiple blanks inside fence",
                "# T\n\n```sh\none\n\n\n\ntwo\n```\n",
                false,
            ),
        ];
        for (label, text, expect_md012) in cases {
            let diags = lint(text);
            assert_eq!(
                has_rule(&diags, "MD012"),
                expect_md012,
                "{label}: {diags:?}"
            );
        }
    }

    /// Fenced code suppresses heading lint inside the block and enforces
    /// CommonMark opener/closer matching (inline code, info string, length, tilde).
    #[test]
    fn fenced_code_delimiter_and_content_rules() {
        let fenced_headings = lint("# Title\n\n```sh\n#!/bin/sh\n#NoSpace\n# Title\n```\n");
        assert!(!has_rule(&fenced_headings, "MD018"), "{fenced_headings:?}");
        assert!(!has_rule(&fenced_headings, "MD025"), "{fenced_headings:?}");

        let inline_code = lint("```ls``` lists files.\n\n#Bad\n");
        assert!(
            has_rule(&inline_code, "MD018"),
            "inline code does not open a fence"
        );

        let info_inside = lint("```\n```js\n#NotLinted\n```\n\n#Bad\n");
        assert_eq!(
            info_inside.len(),
            1,
            "an info line inside a block does not close it: {info_inside:?}"
        );

        let four_tick = lint("````\n```\n````\n#RealTypo\n");
        assert!(
            has_rule(&four_tick, "MD018"),
            "a 3-tick line must not close a 4-tick fence: {four_tick:?}"
        );

        let tilde = lint("~~~\n```\n~~~\n#RealTypo\n");
        assert!(
            has_rule(&tilde, "MD018"),
            "a backtick line must not close a tilde fence: {tilde:?}"
        );
    }

    /// The realistic-document control. It carries a FENCED BLOCK with the
    /// blank lines a real document puts around one, because without that this
    /// test passed while every code block in the repo drew a false MD012.
    #[test]
    fn clean_document_has_no_diagnostics() {
        let text = "# Title\n\nA paragraph with *emphasis* and a [link](https://example.com).\n\n## Section\n\n```sh\ncargo install croft\n```\n\nMore text.\n";
        assert!(lint(text).is_empty(), "found: {:?}", lint(text));
    }

    /// Regression guard: the repository's own README draws no false MD012 hits.
    #[test]
    fn repro_readme_has_no_false_md012() {
        let text = include_str!("../README.md");
        let md012: Vec<_> = lint(text)
            .into_iter()
            .filter(|d| d.message.contains("MD012"))
            .collect();
        assert!(
            md012.is_empty(),
            "false MD012 on the repo README: {md012:?}"
        );
    }
}
