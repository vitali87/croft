//! iTerm2-style terminal triggers: user regexes watched against terminal
//! output, each firing an action. The pragmatic action set that covers real
//! trigger usage (per iTerm2 / kitty marks): **highlight** (recolour every
//! visible occurrence, live, scrollback included), **notify** (status-bar
//! notice with `\0`..`\9` capture interpolation), **bell** (status-bar
//! bell notice), **capture** (iTerm2's Capture Output: collect every
//! matched line into the CAPTURES panel, where clicking an entry jumps the
//! pane to that line), and **redact** (#360: paint the match as a run of
//! `•` of the same width, the grid untouched; a click on the mask pops the
//! real text; copies yield the real value unless the rule says
//! `"copy": "masked"`; the scrollback-to-editor dump is always masked). A
//! built-in redact set for the usual key shapes (AWS access key ids, secret
//! access keys and session tokens, OpenAI-style `sk-`, GitHub `ghp_`,
//! GitLab `glpat-`, Slack `xox`, Stripe `sk_live_`, Google `AIza`, JWTs,
//! bearer tokens, URL passwords) is on by default and switched off in
//! Settings. Auto-respond / run-command actions are deliberately absent:
//! they are the classic security footgun (hostile output typing into your
//! shell) and iTerm2 itself ships them behind warnings.
//!
//! Config lives at `~/.config/croft/triggers.json` (same tolerant JSONC
//! loading as `keybindings.json` / `snippets.json`; a bad row skips that row,
//! never blocks startup), reloaded on save.
//!
//! Evaluation model (iTerm2's, the safe one): highlight triggers are painted
//! at render time over the visible rows, so they cost nothing when the pane
//! is idle and persist into scrollback for free; notify / bell triggers are
//! matched once per completed output line by a byte-stream scanner in the
//! PTY reader thread, with escape sequences stripped, a `\r` treated as a
//! line rewrite (progress bars never spam), a hard per-line cap, and
//! alternate-screen content excluded POSITIONALLY (the scanner tracks
//! DECSET/DECRST 47/1047/1049 and RIS through the stream itself, so a
//! full-screen app's bytes never fire while primary text sharing a chunk
//! with a transition still does; iTerm2 skips alt output too).

use regex::Regex;
use std::path::{Path, PathBuf};

/// Hard cap on the completed-line buffer the notify/bell scanner matches
/// against; bytes past it are dropped (iTerm2 caps at the last few wrapped
/// rows for the same reason: never regex a gigabyte `cat`).
pub const LINE_CAP: usize = 2048;

/// What a matched trigger does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerAction {
    /// Recolour the matched span on every visible row (fg/bg from the row).
    Highlight,
    /// Status-bar notice; the message template interpolates `\0`..`\9`.
    Notify,
    /// Status-bar bell notice.
    Bell,
    /// Collect the matched line into the CAPTURES panel (iTerm2's Capture
    /// Output); the message template labels the entry.
    Capture,
    /// Mask the matched span (capture group 1 when the regex has one, else
    /// the whole match) at paint time; see [`redact_spans`].
    Redact,
}

/// The glyph a redacted cell shows. One per masked char, so the row keeps
/// its width and columns line up.
pub const MASK: char = '\u{2022}';

/// One user trigger, compiled and ready to match.
#[derive(Clone, Debug)]
pub struct Trigger {
    pub regex: Regex,
    pub action: TriggerAction,
    /// Highlight colours (either may be absent; the other side of the cell
    /// style is left alone).
    pub fg: Option<(u8, u8, u8)>,
    pub bg: Option<(u8, u8, u8)>,
    /// Notify message template; `\0` = whole match, `\1`..`\9` = groups.
    pub message: Option<String>,
    /// Redact only: a copy of a masked span yields the mask, not the value
    /// (`"copy": "masked"`). Default: copies carry the real text.
    pub copy_masked: bool,
    /// Redact only: an UNLABELLED span (prefix plus body, no further
    /// hyphen) must carry a digit or an uppercase letter to count, so
    /// `sk-` plus a lowercase word is not a key. A labelled span
    /// (`sk-ant-api03-…`) always counts. Built-in `sk-` uses it; user rules
    /// do not.
    pub needs_entropy: bool,
}

/// The user's trigger list. Shared read-only between the app, the render
/// loop, and every pane's reader thread.
#[derive(Clone, Debug, Default)]
pub struct TriggerSet {
    /// The user's own rules, from `triggers.json`.
    pub triggers: Vec<Trigger>,
    /// Whether the built-in secret rules run in front of the user's (see
    /// [`TriggerSet::with_builtin_redactions`]).
    builtin_redactions: bool,
    /// The rules that came from the user's file, for the reload status.
    pub user_rules: usize,
    /// What was wrong with the user's file: it did not parse at all, or
    /// some rows were skipped. None when every row loaded.
    pub problem: Option<String>,
}

/// One highlight span on a row, in char indices (the render colmap
/// translates to grid columns).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HighlightSpan {
    pub start: usize,
    pub len: usize,
    pub fg: Option<(u8, u8, u8)>,
    pub bg: Option<(u8, u8, u8)>,
}

/// One notify/bell/capture firing, drained by the app (status bar for
/// notify/bell, the CAPTURES panel for capture).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerHit {
    pub action: TriggerAction,
    pub message: String,
    /// The whole escape-stripped output line that matched, so a captured
    /// entry can be jumped back to (and shown) in full.
    pub line: String,
    /// Offset just past the newline that completed `line`, in the bytes of
    /// the scan that fired it. The pane's reader stops its parser there to
    /// read where the line landed (#1450).
    pub end: usize,
    /// The pane's id for the row the line starts on, set by its reader for
    /// `capture` hits. The pane keeps that row and moves it with the output
    /// (scrolling, a resize re-wrapping it), so the jump finds THIS line and
    /// not its newest repeat; None otherwise.
    pub anchor: Option<u64>,
}

pub fn triggers_path() -> PathBuf {
    crate::paths::config_dir().join("triggers.json")
}

/// One raw `triggers.json` row before compilation. Unknown actions, bad
/// regexes and disabled rows drop out in [`TriggerSet::from_json`].
#[derive(serde::Deserialize)]
struct TriggerRow {
    regex: String,
    action: String,
    #[serde(default)]
    fg: Option<String>,
    #[serde(default)]
    bg: Option<String>,
    #[serde(default)]
    message: Option<String>,
    /// Redact rows: `"masked"` keeps the mask in copies; anything else
    /// (or absent) copies the real value.
    #[serde(default)]
    copy: Option<String>,
    #[serde(default = "enabled_default")]
    enabled: bool,
}

fn enabled_default() -> bool {
    true
}

/// `#rrggbb` → bytes; anything else is treated as unset.
fn parse_hex(s: &str) -> Option<(u8, u8, u8)> {
    let hex = s.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(hex, 16).ok()?;
    Some(((n >> 16) as u8, (n >> 8) as u8, n as u8))
}

/// The starter file written on first "Open Terminal Triggers (JSON)".
pub const TEMPLATE: &str = r##"// croft terminal triggers: regexes watched on terminal output.
//   "action": "highlight"  recolour every visible occurrence ("fg"/"bg" as #rrggbb)
//             "notify"     status-bar notice ("message" template: \0 whole match, \1-\9 groups)
//             "bell"       status-bar bell notice
//             "capture"    collect matched lines into the CAPTURES panel (click jumps to the line)
//             "redact"     mask the match (group 1 if the regex has one) as •••• on screen;
//                          click the mask to see the value; "copy": "masked" masks copies too.
//                          Built-in key/token rules run first (Settings: Terminal: Redact Secrets).
// Highlights repaint live on the visible screen and persist into scrollback.
// notify/bell/capture fire once per completed output line (never inside full-screen apps).
// "enabled": false keeps a rule without running it.
[
  { "regex": "\\b(ERROR|FATAL|panicked)\\b", "action": "highlight", "fg": "#ffffff", "bg": "#c0392b" },
  { "regex": "\\bwarning\\b", "action": "highlight", "fg": "#000000", "bg": "#e5c07b", "enabled": false },
  { "regex": "(BUILD|Compiling|error): (.+)", "action": "notify", "message": "\\1: \\2", "enabled": false },
  { "regex": "(?i)x-api-key: *(\\S+)", "action": "redact", "copy": "masked", "enabled": false }
]
"##;

impl TriggerSet {
    /// Load `triggers.json`, ignoring unparsable rows (a bad regex skips that
    /// row, never blocks startup). A missing file yields an empty set.
    pub fn load(path: &Path) -> Self {
        let Ok(json) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        Self::from_json(&json)
    }

    pub fn from_json(json: &str) -> Self {
        // Row by row, and JSONC like the template it starts from: parsed
        // as one unit, a trailing comma or one row with `"enabled": "false"`
        // dropped EVERY rule the user wrote, redact rules included, while
        // the reload status still counted the built-ins as active.
        let rows: Vec<serde_json::Value> =
            match serde_json::from_str(&crate::jsonc::strip_jsonc(json)) {
                Ok(rows) => rows,
                Err(e) => {
                    return Self {
                        problem: Some(format!("triggers.json does not parse ({e})")),
                        ..Self::default()
                    };
                }
            };
        let total = rows.len();
        let rows: Vec<TriggerRow> = rows
            .into_iter()
            .filter_map(|r| serde_json::from_value(r).ok())
            .collect();
        let mut skipped = total - rows.len();
        let triggers: Vec<Trigger> = rows
            .into_iter()
            .filter(|r| r.enabled)
            .filter_map(|r| {
                let action = match r.action.as_str() {
                    "highlight" => TriggerAction::Highlight,
                    "notify" => TriggerAction::Notify,
                    "bell" => TriggerAction::Bell,
                    "capture" => TriggerAction::Capture,
                    "redact" => TriggerAction::Redact,
                    _ => return None,
                };
                let Ok(regex) = Regex::new(&r.regex) else {
                    skipped += 1;
                    return None;
                };
                Some(Trigger {
                    regex,
                    action,
                    fg: r.fg.as_deref().and_then(parse_hex),
                    bg: r.bg.as_deref().and_then(parse_hex),
                    message: r.message,
                    copy_masked: r.copy.as_deref() == Some("masked"),
                    needs_entropy: false,
                })
            })
            .collect();
        Self {
            user_rules: triggers.len(),
            triggers,
            builtin_redactions: false,
            problem: (skipped > 0).then(|| {
                format!(
                    "{skipped} row{} of triggers.json skipped",
                    if skipped == 1 { "" } else { "s" }
                )
            }),
        }
    }

    pub fn is_empty(&self) -> bool {
        !self.builtin_redactions && self.triggers.is_empty()
    }

    /// The built-in secret rules in front of the user's own, so a key
    /// shape the user never thought to list is still masked. Off in
    /// Settings ("Terminal: Redact Secrets") means this is never called.
    ///
    /// Only a flag: the rules themselves are compiled once per process, on
    /// the thread startup gives them, and are first needed when a row with
    /// text is masked, so building the editor never waits for them.
    pub fn with_builtin_redactions(mut self) -> Self {
        self.builtin_redactions = true;
        self
    }

    /// Whether any trigger paints (drives the render pass): highlight and
    /// redact both act on the visible rows.
    pub fn has_highlights(&self) -> bool {
        self.builtin_redactions
            || self
                .triggers
                .iter()
                .any(|t| matches!(t.action, TriggerAction::Highlight | TriggerAction::Redact))
    }

    /// Whether any trigger redacts (drives the copy / dump masking).
    pub fn has_redactions(&self) -> bool {
        self.builtin_redactions
            || self
                .triggers
                .iter()
                .any(|t| t.action == TriggerAction::Redact)
    }

    /// Whether any trigger fires events (drives the reader-thread scan). The
    /// built-in rules only redact.
    pub fn has_events(&self) -> bool {
        self.triggers
            .iter()
            .any(|t| !matches!(t.action, TriggerAction::Highlight | TriggerAction::Redact))
    }
}

/// The key and token shapes masked out of the box (#360). Each pattern is
/// anchored on a distinctive prefix so ordinary words never match. A secret
/// with no prefix of its own (a bearer token, an AWS secret access key or
/// session token, a URL password) is anchored on what names it instead
/// (the `Authorization` header, the variable or field name, the `://user:`
/// before it) and masks only the value (group 1), leaving the name
/// readable (#921). PEM bodies are not covered: their base64 lines carry
/// no prefix to anchor on, and masking every long base64 line would eat
/// checksums and blobs. Compiled once per process, and shared by every
/// trigger set that turns them on.
static BUILTIN_REDACTION_PATTERNS: &[(&str, bool)] = &[
    // AWS access key ids.
    (r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b", false),
    // AWS secret access keys, the actual credential: 40 base64
    // chars with no prefix, so anchored on the name in the
    // credentials file, env vars, STS / IAM JSON and the
    // `aws configure` prompt (`AWS Secret Access Key [None]: `).
    (
        r#"(?i:secret[_ ]?access[_ ]?key)(?: \[[^\]]*\])?["']?\s*[:=]\s*["']?([A-Za-z0-9/+=]{40,})"#,
        false,
    ),
    // AWS session tokens (`aws_session_token`, STS `SessionToken`,
    // boto's legacy `aws_security_token`).
    (
        r#"(?i:session_?token|security_?token)["']?\s*[:=]\s*["']?([A-Za-z0-9/+=]{100,})"#,
        false,
    ),
    // OpenAI / Anthropic / OpenRouter-style secret keys: `sk-`, up
    // to three short labels (`sk-proj-`, `sk-ant-api03-`, `sk-or-v1-`)
    // and a long body. Entropy-gated: `sk-` also opens hyphenated
    // prose ("sk-learn-preprocessingpipeline"), whose body is all
    // lowercase letters.
    (r"\bsk-(?:[A-Za-z0-9]{1,10}-){0,3}[A-Za-z0-9_]{16,}\b", true),
    // GitHub tokens: classic (ghp_), OAuth (gho_), app (ghu_/ghs_/ghr_), fine-grained.
    (
        r"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{22,})\b",
        false,
    ),
    // Slack tokens.
    (r"\bxox[abpors]-[A-Za-z0-9-]{10,}\b", false),
    // GitLab tokens: personal (glpat-), deploy (gldt-), runner
    // (glrt-), pipeline trigger (glptt-), OAuth app secret
    // (gloas-), CI job (glcbt-).
    (r"\bgl(?:pat|dt|rt|ptt|oas|cbt)-[A-Za-z0-9_-]{20,}", false),
    // Stripe secret and restricted keys, live and test.
    (r"\b[sr]k_(?:live|test)_[A-Za-z0-9]{16,}", false),
    // Google API keys.
    (r"\bAIza[0-9A-Za-z_-]{35,}", false),
    // The password in a URL's userinfo (`postgres://user:pw@host`);
    // the user and host stay readable. A raw `@` inside the password
    // (`user:pa@ss@host`) is masked too: as URL parsers do, it runs
    // to the last `@` before the path, query or fragment.
    (r"://[^/\s:@]*:([^\s/?#]+)@", false),
    // JWTs: three base64url segments, the first a JSON header.
    (
        r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b",
        false,
    ),
    // `Authorization: Bearer <token>` in header or JSON form
    // (`"Authorization": "Bearer …"`) - only the token is masked.
    // Anchored on the header so "Bearer" as an English word never
    // matches; a closing quote, comma or semicolon stays outside.
    (
        r#"(?i)\bauthorization"? *: *"?bearer +([^\s'",;]{16,})"#,
        false,
    ),
];

/// Optional compiled `RegexSet` prefilter over [`BUILTIN_REDACTION_PATTERNS`]:
/// once background prewarming finishes, rejects non-secret terminal lines in a
/// single multi-pattern DFA pass instead of running 12 individual regex engines
/// on every row. Left uninitialized until prewarm runs so Frame 1 never blocks
/// on compiling the extra set.
static BUILTIN_REDACTIONS_SET: std::sync::OnceLock<regex::RegexSet> = std::sync::OnceLock::new();

/// Compiled per-pattern [`Trigger`] instances matching [`BUILTIN_REDACTION_PATTERNS`],
/// indexed by the match IDs returned from [`BUILTIN_REDACTIONS_SET`]. Compiled
/// once per process and shared by every trigger set that enables built-in redactions.
static BUILTIN_REDACTIONS: std::sync::LazyLock<Vec<Trigger>> = std::sync::LazyLock::new(|| {
    BUILTIN_REDACTION_PATTERNS
        .iter()
        .map(|(r, needs_entropy)| Trigger {
            regex: Regex::new(r).expect("built-in redaction regex compiles"),
            action: TriggerAction::Redact,
            fg: None,
            bg: None,
            message: None,
            copy_masked: false,
            needs_entropy: *needs_entropy,
        })
        .collect()
});

/// Compile the built-in secret rules now, so the first row with text finds
/// them ready. Startup calls this on a thread of its own: compiling them was
/// a fifth of the work every launch did before its first frame. A row that
/// needs them sooner waits for that compile to finish.
pub fn prewarm_builtin_redactions() {
    std::sync::LazyLock::force(&BUILTIN_REDACTIONS);
    let _ = BUILTIN_REDACTIONS_SET.get_or_init(|| {
        regex::RegexSet::new(BUILTIN_REDACTION_PATTERNS.iter().map(|(p, _)| *p))
            .expect("built-in redaction RegexSet compiles")
    });
}

/// One masked span on a row, in char indices.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RedactSpan {
    pub start: usize,
    pub len: usize,
    /// Whether a copy of this span keeps the mask.
    pub copy_masked: bool,
}

/// Every redact-trigger match on `line`: capture group 1 when the regex
/// has one (so a rule can name the secret inside a header), else the
/// whole match. Empty matches are skipped, and a span several rules match
/// is reported once.
pub fn redact_spans(line: &str, set: &TriggerSet) -> Vec<RedactSpan> {
    let mut out = Vec::new();
    redact_spans_into(line, set, &mut out);
    out
}

/// [`redact_spans`] writing into a caller-supplied buffer so the render
/// pass can reuse its capacity across rows and frames.
pub fn redact_spans_into(line: &str, set: &TriggerSet, out: &mut Vec<RedactSpan>) {
    out.clear();
    if !set.has_redactions() {
        return;
    }
    let mut run_rule = |t: &Trigger| {
        let mut push_match = |m: regex::Match<'_>| {
            // The entropy test applies to an UNLABELLED match only: `sk-` plus
            // a body that is all lowercase letters is a hyphenated word, but
            // `sk-ant-api03-…` is a key shape whatever its body looks like.
            // Masking a rare `sk-word-word` costs a click to reveal; missing
            // a real key costs the transcript and history it lands in.
            let labelled = m.as_str().matches('-').count() > 1;
            let body = m.as_str().rsplit('-').next().unwrap_or(m.as_str());
            if m.as_str().is_empty()
                || (t.needs_entropy
                    && !labelled
                    && !body
                        .chars()
                        .any(|c| c.is_ascii_digit() || c.is_ascii_uppercase()))
            {
                return;
            }
            let (start, len) = (
                line[..m.start()].chars().count(),
                m.as_str().chars().count(),
            );
            // Two rules naming the same secret (a `glpat-` token that is
            // also a URL password, a JWT that is also a bearer token) give
            // one span: the status chip counts secrets, not rules.
            if let Some(dup) = out.iter_mut().find(|s| s.start == start && s.len == len) {
                dup.copy_masked |= t.copy_masked;
                return;
            }
            out.push(RedactSpan {
                start,
                len,
                copy_masked: t.copy_masked,
            });
        };
        // Skip allocating `CaptureLocations` on non-matching lines (the
        // common case on every terminal redraw) and on rules without capture
        // group 1.
        if t.regex.captures_len() == 1 {
            for m in t.regex.find_iter(line) {
                push_match(m);
            }
            return;
        }
        if !t.regex.is_match(line) {
            return;
        }
        for caps in t.regex.captures_iter(line) {
            let m = match caps.get(1) {
                Some(g) => g,
                None => match caps.get(0) {
                    Some(m) => m,
                    None => continue,
                },
            };
            push_match(m);
        }
    };
    if set.builtin_redactions && !line.trim().is_empty() {
        let rules = &*BUILTIN_REDACTIONS;
        if let Some(prefilter) = BUILTIN_REDACTIONS_SET.get() {
            if prefilter.is_match(line) {
                for idx in prefilter.matches(line).iter() {
                    run_rule(&rules[idx]);
                }
            }
        } else {
            for t in rules {
                run_rule(t);
            }
        }
    }
    for t in set
        .triggers
        .iter()
        .filter(|t| t.action == TriggerAction::Redact)
    {
        run_rule(t);
    }
}

/// The redacted char ranges `(start, len)` on each of `rows`, matched over
/// soft-wrapped rows joined as in [`mask_rows`], so a range on one row may
/// be the tail of a secret that began on the row above.
pub fn redacted_row_ranges(
    rows: &[String],
    wraps: &[bool],
    set: &TriggerSet,
) -> Vec<Vec<(usize, usize)>> {
    let mut out = vec![Vec::new(); rows.len()];
    let mut i = 0;
    while i < rows.len() {
        let mut j = i;
        while j + 1 < rows.len() && wraps.get(j).copied().unwrap_or(false) {
            j += 1;
        }
        let joined: String = rows[i..=j].concat();
        let spans = redact_spans(&joined, set);
        let mut offset = 0;
        for (r, row) in (i..=j).zip(&rows[i..=j]) {
            let len = row.chars().count();
            for s in &spans {
                let (lo, hi) = (s.start.max(offset), (s.start + s.len).min(offset + len));
                if lo < hi {
                    out[r].push((lo - offset, hi - lo));
                }
            }
            offset += len;
        }
        i = j + 1;
    }
    out
}

/// [`mask_text`] over terminal rows, where `wraps[i]` says row `i`
/// soft-wraps into row `i + 1`. Wrapped rows are masked as the one logical
/// line they are, then split back, so a token the wrap cut in two (a JWT is
/// wider than most panes) is masked on both rows.
pub fn mask_rows(rows: &[String], wraps: &[bool], set: &TriggerSet) -> Vec<String> {
    if !set.has_redactions() {
        return rows.to_vec();
    }
    let mut out = Vec::with_capacity(rows.len());
    let mut i = 0;
    while i < rows.len() {
        let mut j = i;
        while j + 1 < rows.len() && wraps.get(j).copied().unwrap_or(false) {
            j += 1;
        }
        let joined: String = rows[i..=j].concat();
        let masked = mask_text(&joined, set, false);
        let mut chars = masked.chars();
        for row in &rows[i..=j] {
            out.push(chars.by_ref().take(row.chars().count()).collect());
        }
        i = j + 1;
    }
    out
}

/// `text` with every redact-trigger match replaced by [`MASK`] runs of the
/// same char length, line by line. `copy_only` restricts the masking to
/// rules marked `"copy": "masked"` (the clipboard path); `false` masks
/// everything (the scrollback dump, and anything else that leaves the
/// pane as bytes). Returns the input untouched when nothing matches.
pub fn mask_text(text: &str, set: &TriggerSet, copy_only: bool) -> String {
    if !set.has_redactions() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let spans: Vec<RedactSpan> = redact_spans(line, set)
            .into_iter()
            .filter(|s| !copy_only || s.copy_masked)
            .collect();
        if spans.is_empty() {
            out.push_str(line);
            continue;
        }
        for (k, c) in line.chars().enumerate() {
            if spans.iter().any(|s| k >= s.start && k < s.start + s.len) {
                out.push(MASK);
            } else {
                out.push(c);
            }
        }
    }
    out
}

/// Every highlight-trigger match on `line`, as char-index spans.
#[cfg(test)]
pub fn highlight_spans(line: &str, set: &TriggerSet) -> Vec<HighlightSpan> {
    let mut out = Vec::new();
    highlight_spans_into(line, set, &mut out);
    out
}

/// [`highlight_spans`] writing into a caller-supplied buffer so the render
/// pass can reuse its capacity across rows and frames.
pub fn highlight_spans_into(line: &str, set: &TriggerSet, out: &mut Vec<HighlightSpan>) {
    out.clear();
    for t in &set.triggers {
        if t.action != TriggerAction::Highlight {
            continue;
        }
        for m in t.regex.find_iter(line) {
            out.push(HighlightSpan {
                start: line[..m.start()].chars().count(),
                len: m.as_str().chars().count(),
                fg: t.fg,
                bg: t.bg,
            });
        }
    }
}

/// Fill a notify/bell message from its template: `\0` = whole match,
/// `\1`..`\9` = capture groups. No template means the whole match.
fn interpolate(template: Option<&str>, caps: &regex::Captures) -> String {
    let whole = caps.get(0).map(|m| m.as_str()).unwrap_or_default();
    let Some(template) = template else {
        return whole.to_string();
    };
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(d) = chars.peek().and_then(|p| p.to_digit(10))
        {
            chars.next();
            out.push_str(caps.get(d as usize).map(|m| m.as_str()).unwrap_or_default());
        } else {
            out.push(c);
        }
    }
    out
}

/// Byte-stream scanner for notify/bell triggers: strips escape sequences,
/// buffers the current output line (capped), treats `\r` as a line rewrite
/// (reset without matching) and `\n` as line completion (match the event
/// triggers against the finished line).
#[derive(Default)]
pub struct TriggerScanner {
    line: Vec<u8>,
    state: ScanState,
    /// A `\r` was seen and its meaning is still open: followed by `\n` it is
    /// the PTY's plain CRLF line ending (complete the line); followed by
    /// anything else it is an in-place rewrite (reset without matching).
    /// Kept across chunks — a CR can be the last byte of a read.
    cr_pending: bool,
    /// Whether the byte position currently being scanned sits inside the
    /// alternate screen. Tracked POSITIONALLY from DECSET/DECRST 47/1047/
    /// 1049 (and RIS) in the stream itself, so alt-screen content never
    /// fires and primary text sharing a chunk with a transition still does
    /// — the chunk's final terminal mode says nothing about where a line
    /// fell. Requires the scanner to see EVERY chunk, never a gated subset,
    /// or the tracking (and the string state machine) desyncs.
    in_alt: bool,
    /// Streaming DECSET/DECRST parameter state for the CSI currently being
    /// consumed, matching `vte 0.15.0`'s 32-slot parameter limit while handling
    /// leading zeros and arbitrarily long byte lists in O(1) memory (#1168).
    csi: CsiTracker,
}

/// Exact CSI parameter/subparameter slot limit of the locked `vte 0.15.0`
/// parser (`vte::Params::MAX_PARAMS`): a 33rd slot sets `ignoring = true` and
/// causes `vte::ansi::Processor::csi_dispatch` to reject the entire sequence.
const VTE_MAX_PARAMS: usize = 32;

/// Outcome of a finished CSI sequence relevant to trigger scanning and
/// destructive-wipe detection (#1168).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CsiAction {
    /// DECSET (`true`) or DECRST (`false`) toggling the alternate screen
    /// (`47`, `1047`, or `1049`).
    AltScreen(bool),
    /// `ED 2` (`ESC[2J`): erase the visible display.
    EraseDisplay,
    /// `ED 3` (`ESC[3J`): erase scrollback history.
    EraseScrollback,
}

/// Streaming CSI parameter tracker matching `vte 0.15.0` in O(1) memory:
/// handles arbitrary leading zeros and chunk splits without a byte-length cap,
/// ignores executable C0 controls / DEL inside CSI, and rejects sequences that
/// overflow `vte`'s 32 parameter/subparameter slots or carry invalid
/// intermediates (#1168).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CsiTracker {
    /// Entered past the `CsiEntry` prefix-marker slot (after `?`, a digit,
    /// `;`, or `:`).
    past_entry: bool,
    /// Saw the single DEC private marker `?` in `CsiEntry`.
    private: bool,
    /// Disqualified (`CsiIgnore`, extra intermediate, or >32 parameter slots).
    ignored: bool,
    /// Number of parameter/subparameter slots already committed into `vte`'s
    /// 32-slot `Params` array.
    slots: usize,
    /// Current parameter/subparameter value (saturated at `u16::MAX` like `vte`).
    param: u16,
    /// True after a `:` inside the current parameter (subparameters do not
    /// become `param[0]` in `vte::ansi`, though each still occupies one of the
    /// 32 slots).
    in_subparam: bool,
    /// First primary parameter (`params[0][0]`), used for `ED 2` / `ED 3`.
    first_param: Option<u16>,
    /// True if any primary parameter in this private CSI was `47`, `1047`, or
    /// `1049`.
    saw_alt: bool,
}

impl CsiTracker {
    pub(crate) fn reset(&mut self) {
        *self = Self::default();
    }

    fn commit_slot(&mut self, next_is_subparam: bool) {
        if self.slots >= VTE_MAX_PARAMS {
            self.ignored = true;
            return;
        }
        if !self.in_subparam {
            if self.first_param.is_none() {
                self.first_param = Some(self.param);
            }
            if self.private && matches!(self.param, 47 | 1047 | 1049) {
                self.saw_alt = true;
            }
        }
        self.slots += 1;
        self.param = 0;
        self.in_subparam = next_is_subparam;
    }

    pub(crate) fn push(&mut self, b: u8) {
        // Executable C0 controls (CAN/SUB/ESC are handled by the caller) and
        // DEL do not disturb CSI state under VT100 / `vte`.
        if b < 0x20 || b == 0x7f {
            return;
        }
        if self.ignored {
            return;
        }
        if !self.past_entry {
            self.past_entry = true;
            match b {
                b'?' => {
                    self.private = true;
                    return;
                }
                b'0'..=b'9' | b';' | b':' => {}
                // Any other prefix marker (`<`, `=`, `>`) or intermediate byte
                // disqualifies both `('h'|'l', [b'?'])` and `('J', [])`.
                _ => {
                    self.ignored = true;
                    return;
                }
            }
        }
        match b {
            b'0'..=b'9' => {
                if self.slots >= VTE_MAX_PARAMS {
                    self.ignored = true;
                } else {
                    self.param = self
                        .param
                        .saturating_mul(10)
                        .saturating_add(u16::from(b - b'0'));
                }
            }
            b';' => self.commit_slot(false),
            b':' => self.commit_slot(true),
            // Intermediate bytes (`0x20..=0x2f`), repeated private markers
            // (`0x3c..=0x3f`), or non-ASCII bytes invalidate plain DECSET / ED.
            _ => self.ignored = true,
        }
    }

    pub(crate) fn finish(&mut self, final_byte: u8) -> Option<CsiAction> {
        if !self.ignored {
            self.commit_slot(false);
        }
        let action = if self.ignored {
            None
        } else if self.private && self.saw_alt && matches!(final_byte, b'h' | b'l') {
            Some(CsiAction::AltScreen(final_byte == b'h'))
        } else if !self.private && final_byte == b'J' {
            match self.first_param {
                Some(2) => Some(CsiAction::EraseDisplay),
                Some(3) => Some(CsiAction::EraseScrollback),
                _ => None,
            }
        } else {
            None
        };
        self.reset();
        action
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ScanState {
    #[default]
    Ground,
    Esc,
    Csi,
    /// OSC / DCS / APC string bodies: swallowed until BEL or ST.
    InString,
    /// Saw ESC inside a string body (the first half of ST).
    StringEsc,
}

impl TriggerScanner {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed a raw PTY chunk; completed lines are matched against `set`'s
    /// event triggers and any firings appended to `out`.
    pub fn scan(&mut self, bytes: &[u8], set: &TriggerSet, out: &mut Vec<TriggerHit>) {
        self.scan_collect(bytes, set, out, None);
    }

    /// Like [`scan`](Self::scan), additionally pushing every completed
    /// primary-screen line (escape-stripped, blank ones included — batch
    /// matchers care about section-ending blanks) into `lines`, with the
    /// offset just past its newline. The watch problem matchers (#252)
    /// consume these instead of running a second byte scanner over the
    /// same stream.
    pub fn scan_collect(
        &mut self,
        bytes: &[u8],
        set: &TriggerSet,
        out: &mut Vec<TriggerHit>,
        mut lines: Option<&mut Vec<(usize, String)>>,
    ) {
        for (i, &b) in bytes.iter().enumerate() {
            // Resolve a pending `\r` now that its successor is known: CRLF is
            // the PTY line ending (complete), a lone CR rewrites the line in
            // place (progress bars, spinners — reset without matching, so
            // only text that survives to a newline fires).
            if self.cr_pending && self.state == ScanState::Ground {
                self.cr_pending = false;
                if b == b'\n' {
                    self.complete_line(set, out, lines.as_deref_mut(), i + 1);
                    continue;
                }
                self.reset_line();
            }
            match self.state {
                ScanState::Ground => match b {
                    0x1b => self.state = ScanState::Esc,
                    b'\n' => self.complete_line(set, out, lines.as_deref_mut(), i + 1),
                    b'\r' => self.cr_pending = true,
                    0x00..=0x1f | 0x7f => {}
                    _ => {
                        // Past the cap the byte is dropped; the capped prefix
                        // still matches on completion. Alt-screen bytes are
                        // consumed but never accumulated.
                        if !self.in_alt && self.line.len() < LINE_CAP {
                            self.line.push(b);
                        }
                    }
                },
                ScanState::Esc => {
                    self.state = match b {
                        b'[' => ScanState::Csi,
                        b']' | b'P' | b'X' | b'^' | b'_' => ScanState::InString,
                        // RIS: full reset, back on the primary screen.
                        b'c' => {
                            self.set_alt(false);
                            ScanState::Ground
                        }
                        _ => ScanState::Ground,
                    };
                }
                ScanState::Csi => {
                    if (0x40..=0x7e).contains(&b) {
                        if let Some(CsiAction::AltScreen(alt)) = self.csi.finish(b) {
                            self.set_alt(alt);
                        }
                        self.state = ScanState::Ground;
                    } else if b == 0x18 || b == 0x1a {
                        // CAN/SUB cancel the sequence (VT100).
                        self.csi.reset();
                        self.state = ScanState::Ground;
                    } else if b == 0x1b {
                        // ESC inside an incomplete CSI begins a NEW escape;
                        // retaining it as a parameter would let a malformed
                        // CSI swallow the following alt-screen entry.
                        self.csi.reset();
                        self.state = ScanState::Esc;
                    } else {
                        self.csi.push(b);
                    }
                }
                ScanState::InString => match b {
                    0x07 => self.state = ScanState::Ground,
                    0x1b => self.state = ScanState::StringEsc,
                    // CAN/SUB abort the control string (ECMA-48); staying
                    // in-string would swallow ordinary output and the alt
                    // boundary until an unrelated BEL/ST.
                    0x18 | 0x1a => self.state = ScanState::Ground,
                    _ => {}
                },
                ScanState::StringEsc => {
                    // `ESC \` (ST) ends the string; CAN/SUB abort it;
                    // anything else is still string body.
                    self.state = match b {
                        b'\\' => ScanState::Ground,
                        0x18 | 0x1a => ScanState::Ground,
                        _ => ScanState::InString,
                    };
                }
            }
        }
    }

    /// Cross an alt-screen boundary: whatever partial primary line was
    /// pending is stale on both edges (the shell repaints its prompt after
    /// a full-screen app exits), so it must never splice with later text.
    fn set_alt(&mut self, alt: bool) {
        if self.in_alt != alt {
            self.in_alt = alt;
            self.reset_line();
            self.cr_pending = false;
        }
    }

    fn reset_line(&mut self) {
        self.line.clear();
    }

    fn complete_line(
        &mut self,
        set: &TriggerSet,
        out: &mut Vec<TriggerHit>,
        lines: Option<&mut Vec<(usize, String)>>,
        end: usize,
    ) {
        if self.in_alt {
            self.reset_line();
            return;
        }
        if let Some(lines) = lines {
            lines.push((end, String::from_utf8_lossy(&self.line).into_owned()));
        }
        if !self.line.is_empty() {
            let line = String::from_utf8_lossy(&self.line);
            for t in &set.triggers {
                // Paint-only actions never become hits: a redact hit would
                // carry the secret itself into the status bar.
                if matches!(t.action, TriggerAction::Highlight | TriggerAction::Redact) {
                    continue;
                }
                if let Some(caps) = t.regex.captures(&line) {
                    out.push(TriggerHit {
                        action: t.action,
                        message: interpolate(t.message.as_deref(), &caps),
                        line: line.to_string(),
                        end,
                        anchor: None,
                    });
                }
            }
        }
        self.reset_line();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(json: &str) -> TriggerSet {
        TriggerSet::from_json(json)
    }

    /// JSONC config parsing keeps valid rules alongside comments, trailing commas, and bad rows,
    /// reports skipped-row/parse problems, and computes highlight/redaction/event flags.
    #[test]
    fn jsonc_config_parses_all_actions_and_skips_bad_rows() {
        let partial = TriggerSet::from_json(
            r#"[
  // mine
  { "regex": "x-api-key: (\\S+)", "action": "redact" },
  { "regex": "boom", "action": "highlight", "enabled": "false" },
  { "action": "highlight" },
  { "regex": "(", "action": "highlight" },
]"#,
        );
        assert_eq!(partial.user_rules, 1);
        assert_eq!(
            partial.problem.as_deref(),
            Some("3 rows of triggers.json skipped")
        );

        let mixed = set(r##"// comment survives
[
  { "regex": "\\bERROR\\b", "action": "highlight", "fg": "#ffffff", "bg": "#c0392b" },
  { "regex": "((broken", "action": "highlight" },
  { "regex": "done", "action": "notify", "message": "finished: \\0" },
  { "regex": "beep", "action": "bell" },
  { "regex": "off", "action": "notify", "enabled": false },
  { "regex": "what", "action": "unknown-action" }
]"##);
        assert_eq!(
            mixed.triggers.len(),
            3,
            "bad regex, disabled and unknown-action rows must be skipped: {mixed:?}"
        );
        assert!(mixed.has_highlights());
        assert!(mixed.has_events());
        assert!(!mixed.has_redactions());
        assert_eq!(mixed.triggers[0].fg, Some((0xff, 0xff, 0xff)));
        assert_eq!(mixed.triggers[0].bg, Some((0xc0, 0x39, 0x2b)));
        assert_eq!(
            mixed.problem.as_deref(),
            Some("1 row of triggers.json skipped")
        );

        let redact = set(r##"[
  { "regex": "secret=(\\S+)", "action": "redact", "copy": "masked" },
  { "regex": "token=\\S+", "action": "redact" }
]"##);
        assert_eq!(redact.triggers.len(), 2);
        assert!(redact.has_highlights(), "redact rides the paint pass");
        assert!(redact.has_redactions());
        assert!(
            !redact.has_events(),
            "redact never wakes the reader-thread scanner"
        );
        assert!(redact.triggers[0].copy_masked);
        assert!(!redact.triggers[1].copy_masked);

        let broken = TriggerSet::from_json("[{");
        assert_eq!(broken.user_rules, 0);
        assert!(broken.problem.unwrap().contains("does not parse"));
        assert!(set("total garbage").is_empty());
        assert!(set("").is_empty());
    }

    /// Highlight and redact spans use char indices over UTF-8, honour group-1 vs full-match and
    /// copy-masked filtering, and follow secrets across soft-wrapped rows.
    #[test]
    fn highlight_and_redact_spans_respect_char_indices_groups_copy_mode_and_wraps() {
        let hl = set(r##"[
  { "regex": "ERROR", "action": "highlight", "bg": "#c0392b" },
  { "regex": "ok", "action": "highlight", "fg": "#00ff00" }
]"##);
        let hl_spans = highlight_spans("naïve ERROR then ok", &hl);
        assert_eq!(hl_spans.len(), 2, "{hl_spans:?}");
        assert_eq!((hl_spans[0].start, hl_spans[0].len), (6, 5));
        assert_eq!(hl_spans[0].bg, Some((0xc0, 0x39, 0x2b)));
        assert_eq!(hl_spans[0].fg, None);
        assert_eq!((hl_spans[1].start, hl_spans[1].len), (17, 2));

        let rd = set(r##"[
  { "regex": "secret=(\\S+)", "action": "redact", "copy": "masked" },
  { "regex": "token=\\S+", "action": "redact" }
]"##);
        // "naïve secret=" is 13 chars: group 1 starts after '='.
        assert_eq!(
            redact_spans("naïve secret=abc token=xyz", &rd),
            vec![
                RedactSpan {
                    start: 13,
                    len: 3,
                    copy_masked: true,
                },
                RedactSpan {
                    start: 17,
                    len: 9,
                    copy_masked: false,
                },
            ]
        );
        assert_eq!(
            mask_text("naïve secret=abc token=xyz", &rd, false),
            "naïve secret=••• •••••••••",
            "dump masks every rule, width preserved"
        );
        assert_eq!(
            mask_text("naïve secret=abc token=xyz", &rd, true),
            "naïve secret=••• token=xyz",
            "copy masks only rules marked copy=masked"
        );
        assert_eq!(
            mask_text("line one\nsecret=q\n", &rd, false),
            "line one\nsecret=•\n",
            "masking is per line and keeps newlines"
        );

        let builtin = TriggerSet::default().with_builtin_redactions();
        let rows = [
            String::from("GH=ghp_abcdefghij"),
            String::from("klmnopqrstuvwxyz0123456789 ok"),
        ];
        let ranges = redacted_row_ranges(&rows, &[true, false], &builtin);
        assert_eq!(ranges[0], vec![(3, 14)]);
        assert_eq!(ranges[1], vec![(0, 26)]);
        assert!(redacted_row_ranges(&rows, &[false, false], &builtin)[0].is_empty());
    }

    /// #360 / #921: built-in redaction masks AWS, OpenAI/Anthropic/OpenRouter, GitHub, Slack,
    /// GitLab, Stripe, Google, JWT, Bearer, and URL password credentials while leaving prose
    /// untouched and deduplicating overlapping rules.
    #[test]
    fn builtin_rules_mask_secrets_and_leave_prose_alone() {
        let s = TriggerSet::default().with_builtin_redactions();
        let masked = |line: &str| mask_text(line, &s, false);
        let dots = |v: &str| "•".repeat(v.chars().count());

        // Samples are split where needed so secret scanners never take them for real keys.
        let secret = concat!("wJalrXUtnFEMI/K7MDENG", "/bPxRfiCYEXAMPLEKEY");
        let token = format!("IQoJb3JpZ2luX2Vj{}", "AbC0/+".repeat(20));
        let glpat = format!("glpat-{}", "abcdefghijklmnopqrst");
        let glrt = format!("glrt-{}", "t1_AbCdEfGhIjKlMnOpQrSt");
        let stripe_live = format!("sk_{}_51H{}", "live", "abcdefGHIJKLmnop1234");
        let stripe_test = format!("rk_{}_{}", "test", "abcdefGHIJKLmnop1234");
        let gapi = format!("AIza{}", "SyA-1234567890abcdefghijklmnopqrstu");

        for (before, value, after, label) in [
            (
                "export AWS_ACCESS_KEY_ID=",
                "AKIAIOSFODNN7EXAMPLE",
                "",
                "AWS key id",
            ),
            (
                "OPENAI_API_KEY=",
                "sk-proj-abcdefghijklmnopqrstuvwxyz0123",
                "",
                "OpenAI sk-proj",
            ),
            (
                "token: ",
                "ghp_abcdefghijklmnopqrstuvwxyz0123456789",
                "",
                "GitHub ghp",
            ),
            (
                "",
                "ghp_abcdefghijklmnopqrstuvwxyzABCDEFGHIJ",
                "",
                "digit-free ghp",
            ),
            ("", "xoxb-123456789012-abcdefGHIJ", "", "Slack xoxb"),
            ("", "xoxb-abcdefghijklmnopqrstuvwx", "", "digit-free xoxb"),
            (
                "",
                "sk-proj-abcdefghijklmnopqrstuvwxyzABCDEFGH",
                "",
                "one-label sk",
            ),
            (
                "",
                "sk-ant-api03-AbCdEf1234567890AbCdEf1234567890",
                "",
                "Anthropic two-label",
            ),
            (
                "",
                "sk-or-v1-abcdef1234567890abcdef1234567890",
                "",
                "OpenRouter two-label",
            ),
            (
                "",
                "sk-abcdefghijklmnopqrstuvwxyzabcdefgH1",
                "",
                "unlabelled mixed sk",
            ),
            (
                "",
                "sk-ant-api03-abcdefghijklmnopqrstuvwxyzabcdef",
                "",
                "labelled lowercase sk",
            ),
            (
                "",
                "sk-learn-preprocessingtransformerspipeline",
                "",
                "labelled lowercase word",
            ),
            (
                r#"{"Authorization": "Bearer "#,
                "tok_abcdef1234567890",
                r#""}"#,
                "JSON bearer",
            ),
            (
                "Authorization: Bearer ",
                "abcdef0123456789ABCDEF",
                ", X-Other: 1",
                "bearer comma",
            ),
            (
                "curl -H 'Authorization: Bearer ",
                "abcdef0123456789ABCDEF",
                "' https://x",
                "bearer quote",
            ),
            (
                "Authorization: Bearer ",
                "abcdef0123456789ABCDEF",
                "",
                "bearer header",
            ),
            (
                "",
                "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c",
                "",
                "JWT",
            ),
            ("aws_secret_access_key = ", secret, "", "AWS ini"),
            ("export AWS_SECRET_ACCESS_KEY=", secret, "", "AWS export"),
            ("AWS_SECRET_ACCESS_KEY='", secret, "'", "AWS single-quoted"),
            ("{'aws_secret_access_key': '", secret, "'}", "AWS dict"),
            ("        \"SecretAccessKey\": \"", secret, "\",", "AWS JSON"),
            (
                "AWS Secret Access Key [None]: ",
                secret,
                "",
                "aws configure prompt",
            ),
            ("aws_session_token = ", &token, "", "AWS session ini"),
            (
                "export AWS_SESSION_TOKEN=",
                &token,
                "",
                "AWS session export",
            ),
            (
                "        \"SessionToken\": \"",
                &token,
                "\"",
                "AWS session JSON",
            ),
            ("key ", &glpat, " end", "GitLab glpat"),
            ("key ", &glrt, " end", "GitLab glrt"),
            ("key ", &stripe_live, " end", "Stripe sk_live"),
            ("key ", &stripe_test, " end", "Stripe rk_test"),
            ("key ", &gapi, " end", "Google AIza"),
            (
                "DATABASE_URL=postgres://admin:",
                "hunter2secret",
                "@db.example.com:5432/app",
                "URL password",
            ),
            ("redis://:", "s3cret", "@cache:6379", "URL empty user"),
            (
                "https://user:",
                "pa@ss",
                "@host/x?to=a@b",
                "URL raw @ in password",
            ),
        ] {
            assert_eq!(
                masked(&format!("{before}{value}{after}")),
                format!("{before}{}{after}", dots(value)),
                "{label}"
            );
        }

        let clone_url = format!(
            "origin https://oauth2:glpat-{}@gitlab.com/x.git",
            "a".repeat(20)
        );
        assert_eq!(
            redact_spans(&clone_url, &s).len(),
            1,
            "a token that is also a URL password is one secret on the status chip"
        );

        for prose in [
            "cargo build --release",
            "Bearer of bad news",
            "Bearer responsibilities matter",
            "run task sk-something-like-this-long",
            "sk-preprocessingtransformerspipeline",
            "the skeleton key",
            "sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
            "AWS_SECRET_ACCESS_KEY=test",
            "aws_secret_access_key = ${AWS_SECRET}",
            "AWS_SESSION_TOKEN=short",
            "https://example.com:8080/path@v2",
            "ssh://git@github.com:22/org/repo.git",
            "git@github.com:org/repo.git",
            "sk_live_short",
            "glpat-short",
        ] {
            assert_eq!(masked(prose), prose, "prose must not be masked: {prose}");
        }

        // User redact rules apply alongside the built-ins.
        let both =
            set(r##"[{ "regex": "hunter2", "action": "redact" }]"##).with_builtin_redactions();
        assert_eq!(mask_text("pw hunter2", &both, false), "pw •••••••");
    }

    /// #1450: `TriggerScanner` strips CSI/OSC escapes, handles `\r` rewrites and (chunk-split)
    /// CRLF, interpolates notify/bell/capture hits with byte end offsets, drops runaway lines
    /// past `LINE_CAP`, and never fires redact rules.
    #[test]
    fn scanner_fires_notify_bell_and_capture_with_line_framing_and_cap() {
        let s = set(r##"[
  { "regex": "BUILD (\\w+)", "action": "notify", "message": "build: \\1" },
  { "regex": "deploy (ok|failed)", "action": "notify" },
  { "regex": "beep", "action": "bell" },
  { "regex": "error\\[(\\w+)\\]", "action": "capture", "message": "rustc \\1" }
]"##);
        assert!(s.has_events());
        let mut sc = TriggerScanner::new();
        let mut out = Vec::new();

        // CSI stripped; fires only on \n with capture interpolation.
        sc.scan(b"\x1b[32mBUILD \x1b[1mFAILED\x1b[0m", &s, &mut out);
        assert!(out.is_empty(), "no newline yet: {out:?}");
        sc.scan(b"\n", &s, &mut out);
        assert_eq!(
            out,
            vec![TriggerHit {
                action: TriggerAction::Notify,
                message: String::from("build: FAILED"),
                line: String::from("BUILD FAILED"),
                end: 1,
                anchor: None,
            }]
        );
        out.clear();

        // Notify without a template reports the whole match.
        sc.scan(b"deploy failed\n", &s, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].message, "deploy failed");
        out.clear();

        // \r rewrites the line; OSC bodies are swallowed even across chunks.
        sc.scan(b"beep 10%\rdone 100%\n", &s, &mut out);
        assert!(out.is_empty(), "text before \\r must not fire: {out:?}");
        sc.scan(b"\x1b]0;beep title", &s, &mut out);
        sc.scan(b"\x07real beep\n", &s, &mut out);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].action, TriggerAction::Bell);
        assert_eq!(out[0].message, "beep");
        out.clear();

        // Plain CRLF and chunk-split CRLF complete the line rather than rewriting it.
        sc.scan(b"beep one\r\n", &s, &mut out);
        assert_eq!(out.len(), 1, "CRLF must complete the line: {out:?}");
        out.clear();
        sc.scan(b"beep two\r", &s, &mut out);
        sc.scan(b"\n", &s, &mut out);
        assert_eq!(out.len(), 1, "chunk-split CRLF must complete: {out:?}");
        out.clear();

        // Capture reports the full line and byte offset just past its newline (#1450).
        sc.scan(b"error[E0308]: mismatched types\r\n", &s, &mut out);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].action, TriggerAction::Capture);
        assert_eq!(out[0].message, "rustc E0308");
        assert_eq!(out[0].line, "error[E0308]: mismatched types");
        out.clear();
        sc.scan(b"ok\r\nerror[E1]: x\r\nmore\n", &s, &mut out);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].end, "ok\r\nerror[E1]: x\r\n".len());
        out.clear();

        // Bytes past LINE_CAP are dropped.
        let long = vec![b'x'; LINE_CAP + 512];
        sc.scan(&long, &s, &mut out);
        sc.scan(b"beep\n", &s, &mut out);
        assert!(
            out.is_empty(),
            "bytes past LINE_CAP must not match: {out:?}"
        );

        // Redact rules (built-in and user) paint only and never fire as status-bar hits.
        let builtin = TriggerSet::default().with_builtin_redactions();
        assert!(!builtin.has_events());
        sc.scan(b"key AKIAIOSFODNN7EXAMPLE end\n", &builtin, &mut out);
        let user_redact = set(r##"[{ "regex": "hunter2", "action": "redact" }]"##);
        sc.scan(b"pw hunter2\n", &user_redact, &mut out);
        assert!(out.is_empty(), "redact rules must never fire: {out:?}");
    }

    /// The scanner tracks alt-screen entry/exit POSITIONALLY through the
    /// byte stream: alt-screen content never fires, primary text sharing a
    /// chunk with an alt transition still does, and a partial primary line
    /// interrupted by an alt round trip never splices with post-exit text.
    #[test]
    fn scanner_tracks_the_alt_screen_positionally() {
        let s = set(r##"[
  { "regex": "SECRET", "action": "notify" },
  { "regex": "BUILD FAILED", "action": "notify" },
  { "regex": "ERROR: failed", "action": "notify" }
]"##);
        let mut sc = TriggerScanner::new();
        let mut out = Vec::new();
        // (a) Content that only ever existed on the alt screen must not
        // fire, even though the chunk ENDS back on the primary screen.
        sc.scan(b"\x1b[?1049hSECRET\n\x1b[?1049l", &s, &mut out);
        assert!(out.is_empty(), "alt-screen content fired: {out:?}");
        // (b) Primary text in the same chunk as the alt ENTRY still fires.
        sc.scan(b"BUILD FAILED\n\x1b[?1049h", &s, &mut out);
        assert_eq!(out.len(), 1, "primary text before alt entry: {out:?}");
        assert_eq!(out[0].line, "BUILD FAILED");
        out.clear();
        sc.scan(b"\x1b[?1049l", &s, &mut out);
        // (c) A partial primary line interrupted by an alt round trip must
        // not splice with post-exit output into a line never printed.
        sc.scan(b"ERR", &s, &mut out);
        sc.scan(b"\x1b[?1049halt stuff\x1b[?1049l", &s, &mut out);
        sc.scan(b"OR: failed\n", &s, &mut out);
        assert!(out.is_empty(), "spliced a line never printed: {out:?}");
        // Multi-parameter DECSET lists count too (\x1b[?1002;1049h).
        sc.scan(b"\x1b[?1002;1049hSECRET\n\x1b[?1049;1002l", &s, &mut out);
        assert!(out.is_empty(), "combined DECSET alt entry missed: {out:?}");
        // And RIS resets to the primary screen.
        sc.scan(b"\x1b[?1049h\x1bcBUILD FAILED\n", &s, &mut out);
        assert_eq!(out.len(), 1, "RIS must exit the alt screen: {out:?}");
    }

    /// #1168: leading zeros (`ESC[?01049h`, `ESC[?0047h`) and long DECSET
    /// parameter lists (>32 bytes before `1049`) are valid VT100/alacritty
    /// alt-screen transitions and must suppress triggers on the alt screen.
    #[test]
    fn scanner_tracks_leading_zero_and_long_decset_alt_screen_lists() {
        let s = set(r##"[
  { "regex": "SECRET", "action": "capture" },
  { "regex": "PRIMARY OK", "action": "notify" }
]"##);
        let mut sc = TriggerScanner::new();
        let mut out = Vec::new();

        // Leading zeros on 1049, 1047, and 47.
        for (enter, leave) in [
            (b"\x1b[?01049h".as_slice(), b"\x1b[?01049l".as_slice()),
            (b"\x1b[?0001047h", b"\x1b[?0001047l"),
            (b"\x1b[?0047h", b"\x1b[?0047l"),
        ] {
            let mut bytes = Vec::new();
            bytes.extend_from_slice(enter);
            bytes.extend_from_slice(b"SECRET tok lz\n");
            bytes.extend_from_slice(leave);
            bytes.extend_from_slice(b"PRIMARY OK\n");
            sc.scan(&bytes, &s, &mut out);
            assert_eq!(out.len(), 1, "leading-zero alt transition leaked: {out:?}");
            assert_eq!(out[0].line, "PRIMARY OK");
            out.clear();
        }

        // Long DECSET list (>32 bytes before 1049), fed both whole and byte-by-byte.
        let long_enter = b"\x1b[?1000;1001;1002;1003;1004;1005;1006;1049h";
        let long_leave = b"\x1b[?1000;1001;1002;1003;1004;1005;1006;1049l";
        let mut bytes = Vec::new();
        bytes.extend_from_slice(long_enter);
        bytes.extend_from_slice(b"SECRET tok long\n");
        bytes.extend_from_slice(long_leave);
        bytes.extend_from_slice(b"PRIMARY OK\n");
        sc.scan(&bytes, &s, &mut out);
        assert_eq!(out.len(), 1, "long DECSET alt transition leaked: {out:?}");
        assert_eq!(out[0].line, "PRIMARY OK");
        out.clear();

        for chunk in bytes.chunks(1) {
            sc.scan(chunk, &s, &mut out);
        }
        assert_eq!(out.len(), 1, "chunked long DECSET leaked: {out:?}");
        assert_eq!(out[0].line, "PRIMARY OK");
        out.clear();

        // Non-DECSET sequences (missing `?`, intermediate bytes, u16 overflow)
        // must NOT enter the alt screen.
        sc.scan(
            b"\x1b[1049h\x1b[?1049 h\x1b[?4294968345hPRIMARY OK\n",
            &s,
            &mut out,
        );
        assert_eq!(
            out.len(),
            1,
            "non-DECSET wrongly entered alt screen: {out:?}"
        );
        assert_eq!(out[0].line, "PRIMARY OK");
        out.clear();

        // vte 0.15.0 accepts up to 32 parameter/subparameter slots and ignores
        // the entire CSI once a 33rd slot arrives: an overflowed DECRST must
        // NOT exit the alt screen and leak alt-screen secrets.
        let mut overflow_exit = b"\x1b[?1049h\x1b[?".to_vec();
        for _ in 0..32 {
            overflow_exit.extend_from_slice(b"0;");
        }
        overflow_exit.extend_from_slice(b"1049lSECRET tok overflow\n\x1b[?1049lPRIMARY OK\n");
        sc.scan(&overflow_exit, &s, &mut out);
        assert_eq!(
            out.len(),
            1,
            "33-slot overflowed DECRST wrongly exited alt screen: {out:?}"
        );
        assert_eq!(out[0].line, "PRIMARY OK");
        out.clear();

        // Exactly 32 slots (31 prefixes + 1049) is accepted by vte 0.15.0.
        let mut exact_32 = b"\x1b[?".to_vec();
        for _ in 0..31 {
            exact_32.extend_from_slice(b"1000;");
        }
        exact_32.extend_from_slice(b"1049hSECRET tok 32\n\x1b[?1049lPRIMARY OK\n");
        sc.scan(&exact_32, &s, &mut out);
        assert_eq!(
            out.len(),
            1,
            "32-slot DECSET must still suppress alt screen: {out:?}"
        );
        assert_eq!(out[0].line, "PRIMARY OK");
    }

    /// VT100/ECMA-48 aborts (CAN/SUB/ESC in CSI, CAN/SUB in OSC/DCS/APC/PM/SOS) release the
    /// scanner so following primary text and alt-screen entries are never swallowed.
    #[test]
    fn cancelled_csi_and_control_strings_preserve_alt_screen_tracking() {
        let s = set(
            r##"[ { "regex": "PRIMARY OK", "action": "notify" }, { "regex": "SECRET", "action": "notify" } ]"##,
        );
        let mut sc = TriggerScanner::new();
        let mut out = Vec::new();
        for (label, seq) in [
            (
                "CAN-cancelled CSI",
                b"\x1b[\x18\x1b[?1049hSECRET\n\x1b[?1049l".as_slice(),
            ),
            (
                "SUB-cancelled CSI",
                b"\x1b[12\x1a\x1b[?1049hSECRET\n\x1b[?1049l",
            ),
            ("ESC-in-CSI", b"\x1b[12\x1b[?1049hSECRET\n\x1b[?1049l"),
        ] {
            sc.scan(seq, &s, &mut out);
            assert!(out.is_empty(), "{label} ate the alt entry: {out:?}");
        }

        for intro in [b"\x1b]".as_slice(), b"\x1bP", b"\x1b_", b"\x1b^", b"\x1bX"] {
            for cancel in [0x18u8, 0x1a] {
                let mut sc = TriggerScanner::new();
                let mut out = Vec::new();
                let mut bytes = Vec::new();
                bytes.extend_from_slice(intro);
                bytes.extend_from_slice(b"unterminated-body");
                bytes.push(cancel);
                bytes.extend_from_slice(b"PRIMARY OK\n\x1b[?1049hSECRET\n\x1b[?1049l");
                sc.scan(&bytes, &s, &mut out);
                assert_eq!(
                    out.len(),
                    1,
                    "intro {intro:?} cancel {cancel:#x}: cancelled string must release scanner: {out:?}"
                );
                assert_eq!(
                    out[0].line, "PRIMARY OK",
                    "intro {intro:?} cancel {cancel:#x}"
                );
            }
        }
    }
}
