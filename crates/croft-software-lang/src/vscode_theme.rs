//! VS Code colour theme import (#350): turn a `.json` theme into a croft
//! `[[themes]]` manifest.
//!
//! croft ships fifteen themes as data; VS Code has tens of thousands, and a
//! user switching editors arrives with one they already like. The formats are
//! close enough to convert and different enough that the conversion is a real
//! mapping rather than a rename: VS Code names hundreds of workbench keys and
//! colours code by TextMate scope, while a croft theme is a small fixed
//! palette (chrome, the 16 ANSI slots, and eight syntax roles).
//!
//! # What this does NOT do
//!
//! No extension code is run. This module reads a JSON file; fetching one
//! from the marketplace lives in [`crate::marketplace`], which downloads
//! the `.vsix`, lifts out exactly one theme JSON, and discards the rest —
//! nothing is installed into an extensions directory and nothing in the
//! archive is executed.
//!
//! # Fidelity
//!
//! A converted theme is an approximation of a design made against a much
//! larger surface, and the two places it shows are recorded rather than
//! hidden: keys VS Code has and croft does not are dropped, and croft slots
//! the source theme never filled are derived from the ones it did. Every
//! derivation is reported in [`Converted::notes`] so the user can see which
//! colours were chosen for them rather than by their theme's author.

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// How deep an `include` chain may go. Themes legitimately extend a base
/// (`dark_plus` includes `dark_vs`), and a cycle would otherwise hang.
const MAX_INCLUDE_DEPTH: usize = 8;

/// The raw shape of a VS Code theme file. Every field is optional: themes in
/// the wild omit any of them, and an import that refused the file would be
/// less useful than one that derives what is missing and says so.
#[derive(Debug, Default)]
struct RawTheme {
    name: Option<String>,
    /// `"dark"`, `"light"`, or `"hc"` variants. Decides the fallbacks.
    kind: Option<String>,
    /// A relative path to a base theme this one extends.
    include: Option<String>,
    colors: BTreeMap<String, String>,
    /// Colour keys explicitly set to `null` (VS Code's "unset"), so an
    /// overriding theme clears a colour inherited from its `include` base
    /// (#1034).
    unset_colors: Vec<String>,
    /// Non-string entries in `colors` (`null`, arrays, etc.) skipped instead
    /// of aborting the import, with their JSON value kind for the conversion
    /// note (#1034).
    dropped_colors: Vec<(String, &'static str)>,
    token_colors: Vec<TokenColor>,
    /// `semanticTokenColors`: a map of semantic token type to colour (or to
    /// an object carrying one). Consulted only where `tokenColors` left a
    /// role empty, since TextMate scopes are what most themes actually
    /// design against.
    semantic: BTreeMap<String, Value>,
    /// `tokenColors` entries croft could not read, counted so the import can
    /// say so rather than quietly colouring less than the theme asked for.
    dropped_rules: usize,
    /// `tokenColors` given as a path to a TextMate `.tmTheme` (or JSON)
    /// file beside the theme rather than inline rules (#1177), read by
    /// [`load_chain`] relative to the theme.
    token_colors_file: Option<String>,
}

/// Human-facing JSON type name for diagnostic notes and parse errors (#1034).
fn json_value_kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

/// Read an optional string field from a theme object, naming the field path on
/// a type mismatch instead of returning an anonymous serde error (#1034).
fn opt_string_field(obj: &serde_json::Map<String, Value>, field: &str) -> Result<Option<String>> {
    match obj.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(other) => Err(anyhow!(
            "{field}: expected a string, found {}",
            json_value_kind(other)
        )),
    }
}

/// One `tokenColors` rule. `scope` is a string or a list of them, and both
/// spellings appear in popular themes.
#[derive(Debug, Clone, Deserialize)]
struct TokenColor {
    #[serde(default)]
    scope: ScopeField,
    #[serde(default)]
    settings: TokenSettings,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct TokenSettings {
    #[serde(default)]
    foreground: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum ScopeField {
    One(String),
    Many(Vec<String>),
}

impl Default for ScopeField {
    fn default() -> Self {
        // A rule with no scope is the theme's DEFAULT rule (the editor
        // foreground), which is a real and common case, not a malformed one.
        ScopeField::Many(Vec::new())
    }
}

impl ScopeField {
    /// The scopes this rule claims, with VS Code's comma-separated spelling
    /// (`"a, b"` inside one string) expanded.
    fn scopes(&self) -> Vec<String> {
        let raw: Vec<&str> = match self {
            ScopeField::One(s) => vec![s.as_str()],
            ScopeField::Many(v) => v.iter().map(String::as_str).collect(),
        };
        raw.iter()
            .flat_map(|s| s.split(','))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    }
}

/// The result of a conversion: the manifest to write, plus what had to be
/// invented along the way.
#[derive(Debug, Clone)]
pub struct Converted {
    /// Stable theme id, also the extension directory name.
    pub id: String,
    /// Human-facing label for the theme picker.
    pub label: String,
    /// The complete `extension.toml` to write.
    pub manifest: String,
    /// Everything the user should know about this conversion: colours croft
    /// had to derive, an id that had to change, rules that could not be read.
    /// Shown by the CLI, because each is a choice croft made on the user's
    /// behalf, and silently making them is how an import "works" while
    /// looking wrong.
    pub notes: Vec<String>,
}

/// An RGB triple. Alpha is resolved at parse time rather than carried.
type Rgb = (u8, u8, u8);

/// Parse `#rgb`, `#rrggbb`, or `#rrggbbaa`, compositing any alpha over `over`.
///
/// VS Code's selection and overlay colours are routinely translucent
/// (`#264f4a80`), and croft's palette is opaque. Dropping the alpha would
/// hand back a colour far more saturated than the one the theme's author
/// designed, so the channel is composited against the surface the colour
/// actually sits on, which is what a reader sees in VS Code.
fn parse_color(raw: &str, over: Rgb) -> Option<Rgb> {
    let s = raw.trim().strip_prefix('#')?;
    // Byte lengths and byte-range slicing below, so a non-ASCII value would
    // index mid-character and panic: "#\u{20ac}" is one character and THREE
    // bytes, so it reaches the three-digit arm and slices `&s[0..1]`. A
    // colour is hex digits by definition, so anything else is simply not one.
    if !s.is_ascii() {
        return None;
    }
    let hex = |b: &str| u8::from_str_radix(b, 16).ok();
    let (r, g, b, a) = match s.len() {
        3 => {
            let d = |i: usize| hex(&s[i..i + 1]).map(|v| v * 17);
            (d(0)?, d(1)?, d(2)?, 255)
        }
        4 => {
            let d = |i: usize| hex(&s[i..i + 1]).map(|v| v * 17);
            (d(0)?, d(1)?, d(2)?, d(3)?)
        }
        6 => (hex(&s[0..2])?, hex(&s[2..4])?, hex(&s[4..6])?, 255),
        8 => (
            hex(&s[0..2])?,
            hex(&s[2..4])?,
            hex(&s[4..6])?,
            hex(&s[6..8])?,
        ),
        _ => return None,
    };
    if a == 255 {
        return Some((r, g, b));
    }
    let blend = |c: u8, base: u8| {
        let c = c as u32 * a as u32 + base as u32 * (255 - a as u32);
        (c / 255) as u8
    };
    Some((blend(r, over.0), blend(g, over.1), blend(b, over.2)))
}

fn hex_of(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

/// Move `c` toward white (positive) or black (negative) by `amount` of the
/// remaining distance. Used only for slots the source theme never named.
fn shade(c: Rgb, amount: f32) -> Rgb {
    let f = |v: u8| {
        let v = v as f32;
        let target = if amount >= 0.0 { 255.0 } else { 0.0 };
        (v + (target - v) * amount.abs()).clamp(0.0, 255.0) as u8
    };
    (f(c.0), f(c.1), f(c.2))
}

/// Load a theme file and every file it `include`s, base first.
fn load_chain(path: &Path, depth: usize, out: &mut Vec<RawTheme>) -> Result<()> {
    if depth > MAX_INCLUDE_DEPTH {
        return Err(anyhow!(
            "include chain deeper than {MAX_INCLUDE_DEPTH} files (a cycle?)"
        ));
    }
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let mut theme = parse_theme(&raw).with_context(|| format!("parsing {}", path.display()))?;
    if let Some(file) = theme.token_colors_file.take() {
        let file = beside(path, &file, "tokenColors")?;
        let (rules, dropped) = read_token_colors_file(&file)
            .with_context(|| format!("reading tokenColors file {}", file.display()))?;
        theme.token_colors = rules;
        theme.dropped_rules += dropped;
    }
    if let Some(inc) = theme.include.clone() {
        let base = beside(path, &inc, "include")?;
        load_chain(&base, depth + 1, out)?;
    }
    out.push(theme);
    Ok(())
}

/// `rel`, a file the theme at `theme` names in its `field`, resolved
/// beside it. Relative to the theme, and relative ONLY: an absolute path in
/// a downloaded theme has no business being read, and a theme that needs
/// one is broken rather than unsupported.
fn beside(theme: &Path, rel: &str, field: &str) -> Result<PathBuf> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        // A theme extends a sibling base, never something outside its own
        // directory. Refusing traversal keeps a downloaded theme file from
        // naming a path it has no business reading.
        return Err(anyhow!(
            "{field} must be a relative path inside the theme's directory, got {rel}"
        ));
    }
    Ok(theme
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join(rel_path))
}

/// The rules of a `tokenColors` file (#1177): a TextMate `.tmTheme` plist,
/// whose `settings` array has the same shape as `tokenColors`, or a JSON
/// file holding the array (bare or under `tokenColors`), with the count of
/// rules croft could not read.
fn read_token_colors_file(path: &Path) -> Result<(Vec<TokenColor>, usize)> {
    let bytes = std::fs::read(path)?;
    let is_json = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("json"));
    let doc: Value = if is_json {
        serde_json::from_str(&crate::jsonc::strip_jsonc(&String::from_utf8_lossy(&bytes)))?
    } else {
        plist::from_bytes(&bytes)?
    };
    let rules = if doc.is_array() {
        doc
    } else {
        doc.get("tokenColors")
            .or_else(|| doc.get("settings"))
            .cloned()
            .ok_or_else(|| anyhow!("it has no settings or tokenColors rules"))?
    };
    Ok(read_rules(rules))
}

/// `tokens`, a `tokenColors` array, as the rules croft can read and the
/// count of those it could not.
fn read_rules(tokens: Value) -> (Vec<TokenColor>, usize) {
    // Per RULE, not all-or-nothing. Deserialising the whole array at once
    // means one rule croft cannot read (`{"scope": null}` appears in real
    // themes) drops EVERY token colour, and `unwrap_or_default` turns that
    // into an empty list with no diagnostic: the theme imports looking fine
    // and renders with croft's Base16 palette throughout.
    let rules: Vec<Value> = serde_json::from_value(tokens).unwrap_or_default();
    let total = rules.len();
    let read: Vec<TokenColor> = rules
        .into_iter()
        .filter_map(|r| serde_json::from_value::<TokenColor>(r).ok())
        .collect();
    let dropped = total - read.len();
    (read, dropped)
}

/// Parse one theme document, tolerating VS Code's JSONC extras and skipping
/// non-string entries in `colors` (`null` for "unset" in Night Owl, arrays in
/// GitHub Dark) the way VS Code does (#1034).
fn parse_theme(raw: &str) -> Result<RawTheme> {
    // `crate::jsonc::strip_jsonc` walks CHARS. The copy that used to live in
    // `workspace.rs` walked bytes and turned a non-ASCII theme name
    // ("Caf\u{e9} Noir") into mojibake (#396); it was deleted in favour of
    // this one, which is why there is only ever one of these.
    let stripped = crate::jsonc::strip_jsonc(raw);
    let value: serde_json::Value = serde_json::from_str(&stripped)?;
    let Some(obj) = value.as_object() else {
        return Err(anyhow!(
            "theme root: expected a JSON object, found {}",
            json_value_kind(&value)
        ));
    };
    let mut theme = RawTheme {
        name: opt_string_field(obj, "name")?,
        kind: opt_string_field(obj, "type")?,
        include: opt_string_field(obj, "include")?,
        ..RawTheme::default()
    };
    match obj.get("colors") {
        None | Some(Value::Null) => {}
        Some(Value::Object(map)) => {
            for (k, v) in map {
                match v {
                    Value::String(s) => {
                        theme.colors.insert(k.clone(), s.clone());
                    }
                    Value::Null => {
                        theme.unset_colors.push(k.clone());
                        theme.dropped_colors.push((k.clone(), "null"));
                    }
                    other => {
                        theme
                            .dropped_colors
                            .push((k.clone(), json_value_kind(other)));
                    }
                }
            }
        }
        Some(other) => {
            return Err(anyhow!(
                "colors: expected a JSON object, found {}",
                json_value_kind(other)
            ));
        }
    }
    theme.semantic = obj
        .get("semanticTokenColors")
        .and_then(|v| v.as_object())
        .map(|m| {
            m.iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect::<BTreeMap<String, Value>>()
        })
        .unwrap_or_default();
    // `tokenColors` is camelCase in the file; take it by hand so a theme using
    // the TextMate `settings` array spelling (older themes) still yields its
    // colours.
    let tokens = obj
        .get("tokenColors")
        .or_else(|| obj.get("settings"))
        .cloned()
        .unwrap_or(serde_json::Value::Array(Vec::new()));
    // A path names a TextMate theme file beside this one (#1177).
    if let Some(file) = tokens.as_str() {
        theme.token_colors_file = Some(file.to_string());
        return Ok(theme);
    }
    (theme.token_colors, theme.dropped_rules) = read_rules(tokens);
    Ok(theme)
}

/// Merge a base theme under an overriding one.
fn merge(base: RawTheme, over: RawTheme) -> RawTheme {
    let mut colors = base.colors;
    for key in &over.unset_colors {
        colors.remove(key);
    }
    colors.extend(over.colors);
    let mut dropped_colors = base.dropped_colors;
    dropped_colors.extend(over.dropped_colors);
    let mut semantic = base.semantic;
    semantic.extend(over.semantic);
    let mut token_colors = base.token_colors;
    // Later rules win in TextMate, and the including file is "later".
    token_colors.extend(over.token_colors);
    RawTheme {
        name: over.name.or(base.name),
        kind: over.kind.or(base.kind),
        include: None,
        colors,
        unset_colors: Vec::new(),
        dropped_colors,
        token_colors,
        semantic,
        dropped_rules: base.dropped_rules + over.dropped_rules,
        token_colors_file: None,
    }
}

/// A semantic token type's colour, if the theme names one.
///
/// VS Code writes either `"function": "#rrggbb"` or
/// `"function": { "foreground": "#rrggbb", "bold": true }`, and a type can
/// carry modifiers (`"variable.readonly"`), which are matched on the type
/// before the dot.
fn semantic_color(theme: &RawTheme, want: &str, over: Rgb) -> Option<Rgb> {
    theme.semantic.iter().find_map(|(key, value)| {
        let ty = key.split(['.', ':']).next().unwrap_or(key);
        if ty != want {
            return None;
        }
        let raw = match value {
            Value::String(s) => Some(s.as_str()),
            Value::Object(o) => o.get("foreground").and_then(Value::as_str),
            _ => None,
        }?;
        parse_color(raw, over)
    })
}

/// The croft syntax roles, each with the TextMate scopes that fill it, most
/// specific first.
///
/// croft colours code by tree-sitter capture and LSP semantic token; VS Code
/// colours it by TextMate scope. The roles do not correspond one-to-one, so
/// each croft role names the scopes a theme author would have coloured for
/// the same thing, and the first one the theme actually defines wins.
const SYNTAX_SCOPES: &[(&str, &[&str])] = &[
    (
        "syn_comment",
        &["comment", "punctuation.definition.comment"],
    ),
    (
        "syn_keyword",
        &["keyword.control", "keyword", "storage.type", "storage"],
    ),
    ("syn_string", &["string.quoted", "string"]),
    (
        "syn_constant",
        &[
            "constant.numeric",
            "constant.language",
            "constant",
            "variable.parameter",
        ],
    ),
    (
        "syn_function",
        &[
            "entity.name.function",
            "support.function",
            "meta.function-call",
        ],
    ),
    (
        "syn_type",
        &[
            "entity.name.type",
            "entity.name.class",
            "support.type",
            "support.class",
        ],
    ),
    (
        "syn_tag",
        &[
            "entity.name.tag",
            "entity.other.attribute-name",
            "support.type.property-name",
        ],
    ),
];

/// Semantic token types that fill each croft role when `tokenColors` did
/// not. Same order as [`SYNTAX_SCOPES`].
const SYNTAX_SEMANTIC: &[(&str, &[&str])] = &[
    ("syn_comment", &["comment"]),
    ("syn_keyword", &["keyword", "modifier"]),
    ("syn_string", &["string"]),
    ("syn_constant", &["number", "parameter", "enumMember"]),
    ("syn_function", &["function", "method"]),
    ("syn_type", &["type", "class", "struct", "interface"]),
    ("syn_tag", &["property", "decorator", "macro"]),
];

/// The colour a theme gives `scope`, by TextMate's specificity rule: the
/// longest matching scope prefix wins, and among equals the last rule does.
fn scope_color(theme: &RawTheme, scope: &str, over: Rgb) -> Option<Rgb> {
    let mut best: Option<(usize, Rgb)> = None;
    for rule in &theme.token_colors {
        let Some(fg) = rule.settings.foreground.as_deref() else {
            continue;
        };
        let Some(color) = parse_color(fg, over) else {
            continue;
        };
        for claimed in rule.scope.scopes() {
            // A descendant selector ("source.js entity.name.function") scopes
            // a rule to a context. croft has no context to match against, so
            // the rule is considered for its LAST element only, and ranked
            // below any rule that claims that scope outright. Keeping the
            // selector whole made such rules dead, and whole themes (Tokyo
            // Night writes most of its rules this way) lost roles to them.
            let (claimed, contextual) = match claimed.rsplit_once(' ') {
                Some((_, last)) => (last.trim().to_string(), true),
                None => (claimed, false),
            };
            if claimed.is_empty() {
                continue;
            }
            // TextMate matches on dot-separated segments, and only ever
            // DOWNWARD: a rule for `keyword` colours `keyword.control.if`,
            // while a rule for `entity.name.function.decorator` colours
            // decorators and says nothing about functions in general.
            //
            // Matching upward as well looks harmless and is not: asked for
            // `entity.name.function`, One Dark Pro answered with the colour of
            // its narrowest function-ish rule and rendered every call yellow
            // instead of blue. A role must be filled by a rule that actually
            // covers it, or fall through to the next scope in its list.
            let matches = scope == claimed || scope.starts_with(&format!("{claimed}."));
            if !matches {
                continue;
            }
            // A contextual rule ranks below every direct one, whatever its
            // dot depth, so a specific rule for another language cannot
            // outrank a plain rule for this scope.
            let specificity = if contextual {
                0
            } else {
                claimed.matches('.').count() + 1
            };
            if best.map(|(s, _)| specificity >= s).unwrap_or(true) {
                best = Some((specificity, color));
            }
        }
    }
    best.map(|(_, c)| c)
}

/// The theme's default foreground: its scope-less `tokenColors` rule, then
/// `editor.foreground`.
fn default_fg(theme: &RawTheme, over: Rgb) -> Option<Rgb> {
    // Later rules win in TextMate, so the LAST scope-less rule is the
    // theme's default foreground, not the first.
    let scopeless = theme
        .token_colors
        .iter()
        .rev()
        .find(|r| r.scope.scopes().is_empty())
        .and_then(|r| r.settings.foreground.as_deref())
        .and_then(|c| parse_color(c, over));
    scopeless.or_else(|| {
        theme
            .colors
            .get("editor.foreground")
            .and_then(|c| parse_color(c, over))
    })
}

/// The 16 ANSI slots, in croft's order, with the workbench key that fills each.
const ANSI_KEYS: [&str; 16] = [
    "terminal.ansiBlack",
    "terminal.ansiRed",
    "terminal.ansiGreen",
    "terminal.ansiYellow",
    "terminal.ansiBlue",
    "terminal.ansiMagenta",
    "terminal.ansiCyan",
    "terminal.ansiWhite",
    "terminal.ansiBrightBlack",
    "terminal.ansiBrightRed",
    "terminal.ansiBrightGreen",
    "terminal.ansiBrightYellow",
    "terminal.ansiBrightBlue",
    "terminal.ansiBrightMagenta",
    "terminal.ansiBrightCyan",
    "terminal.ansiBrightWhite",
];

/// Convert a VS Code theme file (following any `include` chain) into a croft
/// extension manifest.
pub fn convert_file(path: &Path, id_override: Option<&str>) -> Result<Converted> {
    let mut chain = Vec::new();
    load_chain(path, 0, &mut chain)?;
    let merged = chain
        .into_iter()
        .reduce(merge)
        .ok_or_else(|| anyhow!("empty theme"))?;
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| String::from("imported"));
    convert(merged, id_override, &stem)
}

/// A theme name reduced to an id: letters, digits and the marks that belong
/// to them are kept, everything else becomes a separator.
///
/// The property is Unicode categories L, N and **M**, not
/// `char::is_alphanumeric()`, which covers only L and N. Combining marks are
/// not decoration: Devanagari carries them in NFC, so "\u{939}\u{93f}\u{928}\u{94d}\u{926}\u{940}"
/// slugged to "\u{939}\u{93f}\u{928}-\u{926}\u{940}", a word broken in half by a separator, and no amount
/// of normalising first would have helped. Latin text in NFD hits the same
/// edge ("Caf\u{65}\u{301}" becoming "cafe-"), and the damage was
/// position-dependent, since a leading mark survived the `is_empty` guard
/// while an interior one did not.
fn slug(s: &str) -> String {
    use unicode_normalization::UnicodeNormalization;

    static SEPARATORS: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let separators = SEPARATORS.get_or_init(|| {
        regex::Regex::new(r"[^\p{L}\p{N}\p{M}]+").expect("a literal class compiles")
    });
    // Two names that are canonically equivalent (`Café` precomposed, `Cafe`
    // + a combining acute) render identically and are the same theme to
    // anyone; only their bytes differ, by which editor last saved the file.
    // Without this they minted two ids and installed twice (#407). NFC is
    // applied AFTER the lowercase, because lowercasing can expose a
    // composition the uppercase spelling had no precomposed character for
    // (`H` + U+0331 has none; its lowercase `h` + U+0331 composes to
    // U+1E96 `ẖ`). A pass before the lowercase would add nothing: case
    // mapping preserves canonical equivalence, so NFC(lower(s)) already
    // equals NFC(lower(NFC(s))) (swept over every code point and every
    // base + mark pair in review). A name already in NFC normalises to
    // itself, so no existing single-form id changes.
    let lowered: String = s.to_lowercase().nfc().collect();
    let slug = separators
        .replace_all(&lowered, "-")
        .trim_matches('-')
        .to_string();
    // A name of nothing BUT combining marks has no letter or digit to stand
    // on: the id renders as nothing and would install a directory with an
    // invisible name. The old loop rejected such a name as a side effect of
    // its `!out.is_empty()` position guard, which the regex dropped; this
    // says it directly. `is_alphanumeric` is categories L and N, so a mark
    // alone does not satisfy it while any real script does.
    if !slug.chars().any(char::is_alphanumeric) {
        return String::new();
    }
    slug
}

/// The header every generated manifest carries, used to recognise our own
/// output when deciding whether an id is really taken.
const GENERATED_HEADER: &str = "# Imported from a VS Code colour theme by `croft theme-import`.";

/// Ids already in use, so an import cannot shadow a theme croft ships.
///
/// A theme THIS importer wrote is not "in use" for the purposes of a
/// collision: re-importing an updated upstream theme must overwrite its own
/// manifest, as the generated header promises. Counting it minted
/// `one-dark-pro-2`, then `-3`, and grew the picker by an entry per run.
fn existing_ids() -> Vec<String> {
    crate::theme::Theme::all()
        .iter()
        .map(|t| t.id().to_string())
        .filter(|id| !was_generated_by_import(id))
        .collect()
}

/// The `(id, picker label)` of every installed theme. [`convert`] drops
/// only the entry for the id it is about to overwrite, so a re-import does
/// not collide with its own earlier label while imports under other ids
/// still count.
fn existing_labels() -> Vec<(String, String)> {
    crate::theme::Theme::all()
        .iter()
        .map(|t| (t.id().to_string(), t.label().to_string()))
        .collect()
}

/// `label`, or `label (imported)`, `label (imported 2)`, ... until no
/// installed theme wears it (#1628). The picker shows labels only, so an
/// import of a theme croft also ships (Nord, One Dark Pro, Dracula) was a
/// second row with the same name and no way to tell which was which.
fn unique_label(label: &str, taken: &[String]) -> String {
    use unicode_normalization::UnicodeNormalization;
    // Case-folded and canonically composed, so `Éclair` and `éclair`, or
    // the two spellings of `Café`, read as the same label they look like.
    let key = |l: &str| -> String { l.trim().to_lowercase().nfc().collect() };
    let clash = |l: &str| {
        let wanted = key(l);
        taken.iter().any(|t| key(t) == wanted)
    };
    if !clash(label) {
        return label.to_string();
    }
    let imported = format!("{label} (imported)");
    if !clash(&imported) {
        return imported;
    }
    (2..1000)
        .map(|n| format!("{label} (imported {n})"))
        .find(|candidate| !clash(candidate))
        .unwrap_or(imported)
}

/// Whether `id`'s manifest is one this importer wrote.
///
/// COUPLING, stated because every other judgment call in this file is: this
/// reconstructs the directory name (`theme-{id}`) that [`install`] chose,
/// while the loader enumerates every subdirectory and takes each id from the
/// manifest BODY, never comparing directory to id. The two agree for
/// anything this importer wrote and nothing keeps them agreeing. A user who
/// renames the directory therefore gets a fresh suffix on the next import.
///
/// Left as-is deliberately: the trigger needs a hand-rename nothing invites,
/// the failure is a duplicate picker entry rather than lost data, and the
/// user is told through the collision note. Closing it properly means asking
/// the loader which file an id came from, rather than adding a second
/// convention beside it.
fn was_generated_by_import(id: &str) -> bool {
    // Hermetic under test, for the same reason `Theme::all()` is: reading
    // the developer's real ~/.config/croft made a conversion depend on
    // machine state, and a test that imports a theme must not.
    if crate::in_test_harness() {
        return false;
    }
    let path = crate::lsp::manifest::user_extensions_dir()
        .join(format!("theme-{id}"))
        .join("extension.toml");
    std::fs::read_to_string(path)
        .map(|text| text.starts_with(GENERATED_HEADER))
        .unwrap_or(false)
}

/// `wanted`, or `wanted-2`, `wanted-3`, ... until it is free.
///
/// `None` when every candidate is taken. Returning `wanted` on exhaustion
/// would hand back the one value just proved to collide, resurrecting the
/// silent no-op this function exists to prevent: the import would look like
/// it succeeded and the picker would keep showing the other theme.
fn unique_id(wanted: String, taken: &[String]) -> Option<String> {
    if !taken.contains(&wanted) {
        return Some(wanted);
    }
    (2..1000)
        .map(|n| format!("{wanted}-{n}"))
        .find(|candidate| !taken.contains(candidate))
}

fn convert(theme: RawTheme, id_override: Option<&str>, stem: &str) -> Result<Converted> {
    convert_with_taken(
        theme,
        id_override,
        stem,
        &existing_ids(),
        &existing_labels(),
    )
}

#[cfg(test)]
fn convert_with_ids(
    theme: RawTheme,
    id_override: Option<&str>,
    stem: &str,
    taken: &[String],
) -> Result<Converted> {
    convert_with_taken(theme, id_override, stem, taken, &[])
}

/// Convert `theme`, keeping clear of the ids and picker labels in `taken`
/// and `taken_labels`.
fn convert_with_taken(
    theme: RawTheme,
    id_override: Option<&str>,
    stem: &str,
    taken: &[String],
    taken_labels: &[(String, String)],
) -> Result<Converted> {
    let light = theme
        .kind
        .as_deref()
        .map(|k| k.eq_ignore_ascii_case("light"))
        .unwrap_or(false);
    let mut notes: Vec<String> = Vec::new();

    // The background comes first: every translucent colour below composites
    // over it, so resolving it out of order would blend against the wrong base.
    let default_bg: Rgb = if light {
        (0xff, 0xff, 0xff)
    } else {
        (0x1e, 0x1e, 0x1e)
    };
    let bg = theme
        .colors
        .get("editor.background")
        .and_then(|c| parse_color(c, default_bg))
        .unwrap_or_else(|| {
            notes.push(format!(
                "editor.background missing: used VS Code's default {} ground",
                if light { "light" } else { "dark" }
            ));
            default_bg
        });

    let pick = |keys: &[&str]| -> Option<Rgb> {
        keys.iter()
            .find_map(|k| theme.colors.get(*k).and_then(|c| parse_color(c, bg)))
    };

    // Order matters more than it looks. `focusBorder` is the obvious key and
    // the wrong first choice: most themes set it to a muted grey, so leading
    // with it gave One Dark Pro a grey accent while its actual signature
    // colour sat unused in `activityBarBadge.background`.
    let accent = pick(&[
        "activityBarBadge.background",
        "button.background",
        "textLink.foreground",
        "focusBorder",
    ])
    .unwrap_or_else(|| {
        notes.push(String::from(
            "no activityBarBadge / button / textLink / focusBorder colour: accent derived from the background",
        ));
        shade(bg, if light { -0.45 } else { 0.45 })
    });
    let selection = pick(&[
        "editor.selectionBackground",
        "list.activeSelectionBackground",
        "editor.inactiveSelectionBackground",
    ])
    .unwrap_or_else(|| {
        notes.push(String::from(
            "no editor.selectionBackground: selection derived from the accent",
        ));
        shade(accent, -0.35)
    });
    let search = pick(&["input.background", "editorWidget.background"]).unwrap_or_else(|| {
        notes.push(String::from(
            "no input.background: search field derived from the background",
        ));
        shade(bg, if light { -0.06 } else { 0.08 })
    });
    let button =
        pick(&["button.background", "statusBarItem.remoteBackground"]).unwrap_or_else(|| {
            notes.push(String::from(
                "no button.background: button takes the accent",
            ));
            accent
        });

    // Tab chrome is emitted ONLY where the theme named it. `Theme::from_decl`
    // derives every omitted tab colour from the palette above, and writing a
    // derived value into the manifest would freeze croft's guess in place
    // where croft's own derivation would have tracked the theme.
    let tab_strip = pick(&["editorGroupHeader.tabsBackground", "tab.border"]);
    let tab_inactive = pick(&["tab.inactiveBackground"]);
    let tab_active = pick(&["tab.activeBackground"]);
    let tab_hover = pick(&["tab.hoverBackground"]);
    let tab_close_pill = pick(&["tab.activeBorderTop", "tab.activeBorder"]);

    // The OSK caps are croft's own surface; no VS Code theme names them.
    let osk_key = pick(&["keybindingLabel.background", "editorWidget.background"])
        .unwrap_or_else(|| shade(bg, if light { -0.10 } else { 0.14 }));
    let osk_special = shade(osk_key, if light { 0.35 } else { -0.35 });
    let osk_armed = button;

    let mut ansi: Vec<String> = Vec::new();
    let mut missing_ansi = 0usize;
    for key in ANSI_KEYS {
        match theme.colors.get(key).and_then(|c| parse_color(c, bg)) {
            Some(c) => ansi.push(hex_of(c)),
            None => {
                missing_ansi += 1;
                ansi.clear();
                break;
            }
        }
    }
    if missing_ansi > 0 {
        notes.push(String::from(
            "the theme does not define a full terminal.ansi* palette: croft keeps VS Code's default 16 colours, so terminal output may not match the editor",
        ));
    }

    if !theme.dropped_colors.is_empty() {
        let sample: Vec<String> = theme
            .dropped_colors
            .iter()
            .take(3)
            .map(|(k, kind)| format!("{k:?}: {kind}"))
            .collect();
        let more = if theme.dropped_colors.len() > 3 {
            format!(", and {} more", theme.dropped_colors.len() - 3)
        } else {
            String::new()
        };
        notes.push(format!(
            "{} colour(s) in `colors` were not strings and were ignored ({}{})",
            theme.dropped_colors.len(),
            sample.join(", "),
            more
        ));
    }

    if theme.dropped_rules > 0 {
        notes.push(format!(
            "{} tokenColors rule(s) could not be read and were skipped: the code palette may be less complete than the theme intends",
            theme.dropped_rules
        ));
    }

    let fg = default_fg(&theme, bg);
    if fg.is_none() {
        notes.push(String::from(
            "no editor.foreground and no default tokenColors rule: plain text keeps croft's Base16 foreground",
        ));
    }

    let mut syntax: Vec<(String, String)> = Vec::new();
    for (role, scopes) in SYNTAX_SCOPES {
        let from_scopes = scopes.iter().find_map(|s| scope_color(&theme, s, bg));
        // `semanticTokenColors` is the fallback, not the first choice: most
        // themes still design against TextMate scopes, and a theme that sets
        // both means the scope colour for anything without semantic tokens.
        let from_semantic = || {
            SYNTAX_SEMANTIC
                .iter()
                .find(|(r, _)| r == role)
                .and_then(|(_, types)| types.iter().find_map(|t| semantic_color(&theme, t, bg)))
        };
        // Decide first, then record. Pushing the note from inside the
        // `or_else` closure worked only because it is evaluated at most
        // once, which is a property of the call rather than of the code.
        let from_semantic = if from_scopes.is_none() {
            from_semantic()
        } else {
            None
        };
        if from_semantic.is_some() {
            notes.push(format!(
                "{} came from semanticTokenColors: the theme sets no TextMate scope for it, so it may differ from VS Code where semantic highlighting is off",
                role.trim_start_matches("syn_")
            ));
        }
        match from_scopes.or(from_semantic) {
            Some(c) => syntax.push(((*role).to_string(), hex_of(c))),
            None => notes.push(format!(
                "no colour for {}: croft's Base16 default is kept",
                role.trim_start_matches("syn_")
            )),
        }
    }
    if let Some(fg) = fg {
        syntax.push((String::from("syn_fg"), hex_of(fg)));
    }

    let name = theme
        .name
        .clone()
        .unwrap_or_else(|| stem.replace(['-', '_'], " "));
    let wanted = match id_override {
        Some(id) => slug(id),
        None => slug(&name),
    };
    if wanted.is_empty() {
        return Err(anyhow!("could not derive a theme id from {name:?}"));
    }
    // An id that collides with a theme croft already ships is worse than an
    // error: the picker resolves the id to the BUILT-IN, so the import
    // appears to succeed and then does nothing. Importing upstream One Dark
    // Pro produced "one-dark-pro", which croft already has.
    let id = unique_id(wanted.clone(), taken).ok_or_else(|| {
        anyhow!("every id from {wanted:?} to {wanted}-999 is already taken; pass --id")
    })?;
    // The theme being overwritten (an earlier import under this same id)
    // gives up its label; every other installed theme keeps its own.
    let others: Vec<String> = taken_labels
        .iter()
        .filter(|(taken_id, _)| *taken_id != id)
        .map(|(_, label)| label.clone())
        .collect();
    let label = unique_label(&name, &others);
    if id != slug(id_override.unwrap_or(&name)) {
        notes.push(format!(
            "a theme with id {:?} already exists, so this one was installed as {id:?}",
            slug(id_override.unwrap_or(&name))
        ));
    }
    if label != name {
        notes.push(format!(
            "a theme named {name:?} is already installed, so this one shows in the picker as {label:?}"
        ));
    }

    let mut m = String::new();
    m.push_str(GENERATED_HEADER);
    m.push('\n');
    m.push_str(
        "# Regenerate rather than hand-editing: re-running the import overwrites this file.\n",
    );
    for note in &notes {
        // Defense-in-depth: notes live inside single-line TOML comments, so
        // control characters (especially CR/LF) must never break out into
        // active manifest assignments.
        let safe_note: String = note
            .chars()
            .flat_map(|c| {
                if c.is_control() {
                    c.escape_debug().collect::<Vec<_>>()
                } else {
                    vec![c]
                }
            })
            .collect();
        m.push_str(&format!("# note: {safe_note}\n"));
    }
    m.push_str(&format!("id = \"{id}\"\n"));
    m.push_str(&format!("name = \"{}\"\n", toml_escape(&label)));
    m.push_str(&format!(
        "description = \"{} imported from VS Code.\"\n",
        toml_escape(&name)
    ));
    m.push_str("api_version = 1\n\n");
    m.push_str("[[themes]]\n");
    m.push_str(&format!("id = \"{id}\"\n"));
    m.push_str(&format!("label = \"{}\"\n", toml_escape(&label)));
    m.push_str(&format!("background = \"{}\"\n", hex_of(bg)));
    m.push_str(&format!("accent = \"{}\"\n", hex_of(accent)));
    m.push_str(&format!("selection = \"{}\"\n", hex_of(selection)));
    m.push_str(&format!("search = \"{}\"\n", hex_of(search)));
    m.push_str(&format!("button = \"{}\"\n", hex_of(button)));
    m.push_str("gradient = false\n");
    m.push_str(&format!("osk_key = \"{}\"\n", hex_of(osk_key)));
    m.push_str(&format!("osk_special = \"{}\"\n", hex_of(osk_special)));
    m.push_str(&format!("osk_armed = \"{}\"\n", hex_of(osk_armed)));
    for (key, value) in [
        ("tab_strip", tab_strip),
        ("tab_inactive", tab_inactive),
        ("tab_active", tab_active),
        ("tab_hover", tab_hover),
        ("tab_close_pill", tab_close_pill),
    ] {
        if let Some(c) = value {
            m.push_str(&format!("{key} = \"{}\"\n", hex_of(c)));
        }
    }
    if !ansi.is_empty() {
        let quoted: Vec<String> = ansi.iter().map(|c| format!("\"{c}\"")).collect();
        m.push_str(&format!("ansi = [{}]\n", quoted.join(", ")));
    }
    for (key, value) in &syntax {
        m.push_str(&format!("{key} = \"{value}\"\n"));
    }

    Ok(Converted {
        id,
        label,
        manifest: m,
        notes,
    })
}

/// Escape a string for a double-quoted TOML value. Theme names carry
/// quotes and backslashes often enough to matter (`"Andromeda \"Bordered\""`).
fn toml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            // Any other control character has no TOML escape worth guessing
            // at and no business in a theme name; \u form keeps the file
            // parseable rather than truncating it at a stray byte.
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Write a converted theme into the user extensions directory, returning the
/// manifest path.
pub fn install(converted: &Converted) -> Result<Installed> {
    install_into(&crate::lsp::manifest::user_extensions_dir(), converted)
}

/// [`install`] into an explicit extensions directory.
///
/// Split out so a test can write somewhere real without touching
/// `XDG_CONFIG_HOME`: the test binary runs its tests on threads of ONE
/// process, so an env var set by a test is set for every other test running
/// beside it, and the failure lands somewhere unrelated.
pub fn install_into(extensions_dir: &Path, converted: &Converted) -> Result<Installed> {
    let dir = extensions_dir.join(format!("theme-{}", converted.id));
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join("extension.toml");
    // Re-importing is how an upstream change is picked up, so this
    // overwrites, but it must SAY so: a user who did not realise a manifest
    // was already there cannot otherwise tell an update from a clobbering.
    let replaced = path.is_file();
    std::fs::write(&path, &converted.manifest)
        .with_context(|| format!("writing {}", path.display()))?;
    Ok(Installed { path, replaced })
}

/// Where a converted theme landed, and whether it replaced one already there.
pub struct Installed {
    pub path: std::path::PathBuf,
    pub replaced: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A compact but realistic dark theme: workbench colours, a full ANSI
    /// palette, and token rules at several specificities.
    fn dark_fixture() -> &'static str {
        r##"{
            "name": "Fixture Dark",
            "type": "dark",
            "colors": {
                "editor.background": "#1e2030",
                "editor.foreground": "#cad3f5",
                "activityBarBadge.background": "#8aadf4",
                "editor.selectionBackground": "#3a3f58",
                "input.background": "#181926",
                "button.background": "#7dc4e4",
                "editorGroupHeader.tabsBackground": "#181926",
                "tab.inactiveBackground": "#1e2030",
                "tab.activeBackground": "#24273a",
                "terminal.ansiBlack": "#000100",
                "terminal.ansiRed": "#000101",
                "terminal.ansiGreen": "#000102",
                "terminal.ansiYellow": "#000103",
                "terminal.ansiBlue": "#000104",
                "terminal.ansiMagenta": "#000105",
                "terminal.ansiCyan": "#000106",
                "terminal.ansiWhite": "#000107",
                "terminal.ansiBrightBlack": "#000108",
                "terminal.ansiBrightRed": "#000109",
                "terminal.ansiBrightGreen": "#00010a",
                "terminal.ansiBrightYellow": "#00010b",
                "terminal.ansiBrightBlue": "#00010c",
                "terminal.ansiBrightMagenta": "#00010d",
                "terminal.ansiBrightCyan": "#00010e",
                "terminal.ansiBrightWhite": "#00010f"
            },
            "tokenColors": [
                { "settings": { "foreground": "#cad3f5" } },
                { "scope": "comment", "settings": { "foreground": "#6e738d" } },
                { "scope": ["keyword", "storage.type"], "settings": { "foreground": "#c6a0f6" } },
                { "scope": "string", "settings": { "foreground": "#a6da95" } },
                { "scope": "constant.numeric", "settings": { "foreground": "#f5a97f" } },
                { "scope": "entity.name.function", "settings": { "foreground": "#8aadf4" } },
                { "scope": "entity.name.type", "settings": { "foreground": "#eed49f" } },
                { "scope": "entity.name.tag", "settings": { "foreground": "#ed8796" } }
            ]
        }"##
    }

    fn convert_str(src: &str) -> Converted {
        let raw = parse_theme(src).expect("fixture parses");
        convert(raw, None, "fixture").expect("fixture converts")
    }

    const TM_THEME: &str = r##"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>settings</key><array>
<dict><key>settings</key><dict><key>background</key><string>#1e1e1e</string></dict></dict>
<dict><key>scope</key><string>comment</string><key>settings</key><dict><key>foreground</key><string>#6A9955</string></dict></dict>
<dict><key>scope</key><string>keyword</string><key>settings</key><dict><key>foreground</key><string>#569CD6</string></dict></dict>
</array></dict></plist>
"##;

    fn theme_with_token_colors(dir: &Path, token_colors: &str) -> PathBuf {
        let top = dir.join("mytheme-color-theme.json");
        std::fs::write(
            &top,
            format!(
                r##"{{
                "name": "Tm Example",
                "type": "dark",
                "colors": {{ "editor.background": "#1e1e1e", "editor.foreground": "#d4d4d4" }},
                "tokenColors": {token_colors}
            }}"##
            ),
        )
        .unwrap();
        top
    }

    /// The bundled theme a picker label belongs to, for the #1628 tests.
    fn bundled_label(id: &str) -> String {
        crate::theme::Theme::all()
            .iter()
            .find(|t| t.id() == id)
            .map(|t| t.label().to_string())
            .expect("a bundled theme")
    }

    fn picker_label(converted: &Converted) -> String {
        crate::lsp::manifest::parse(&converted.manifest)
            .expect("the manifest parses")
            .themes[0]
            .label
            .clone()
    }

    /// The output must be a manifest croft can actually load: chrome, ordered
    /// 16-slot ANSI palette, all 8 syntax roles, and tab colours emitted only
    /// when the source theme named them.
    #[test]
    fn the_generated_manifest_parses_as_a_croft_theme() {
        let converted = convert_str(dark_fixture());
        let manifest =
            crate::lsp::manifest::parse(&converted.manifest).expect("croft parses the manifest");
        assert_eq!(manifest.themes.len(), 1);
        let t = &manifest.themes[0];
        assert_eq!(t.id, "fixture-dark");
        assert_eq!(t.label, "Fixture Dark");
        assert_eq!(t.background, "#1e2030");
        assert_eq!(t.accent, "#8aadf4", "the badge colour, not focusBorder");
        assert_eq!(t.selection, "#3a3f58");
        assert_eq!(t.search, "#181926");
        assert_eq!(t.button, "#7dc4e4");
        let expected_ansi: Vec<String> = (0..16).map(|i| format!("#0001{i:02x}")).collect();
        assert_eq!(t.ansi, expected_ansi, "ANSI slots in croft order");
        assert_eq!(t.syn_keyword, "#c6a0f6");
        assert_eq!(t.syn_string, "#a6da95");
        assert_eq!(t.syn_comment, "#6e738d");
        assert_eq!(t.syn_constant, "#f5a97f");
        assert_eq!(t.syn_function, "#8aadf4");
        assert_eq!(t.syn_type, "#eed49f");
        assert_eq!(t.syn_tag, "#ed8796");
        assert_eq!(t.syn_fg, "#cad3f5", "the scope-less rule is the default fg");

        // Tab chrome is emitted only where the source theme named it.
        let bare =
            convert_str(r##"{ "type": "dark", "colors": { "editor.background": "#101010" } }"##);
        assert!(!bare.manifest.contains("tab_strip"), "{}", bare.manifest);
        let partial = convert_str(
            r##"{
                "type": "dark",
                "colors": { "editor.background": "#101010", "tab.activeBackground": "#202020" }
            }"##,
        );
        assert!(partial.manifest.contains("tab_active = \"#202020\""));
        assert!(!partial.manifest.contains("tab_hover"));
    }

    /// `parse_color` refuses non-ASCII inputs without slicing mid-character,
    /// expands 3-digit hex and composites translucent colours over the ground,
    /// and `parse_theme` tolerates JSONC comments and trailing commas.
    #[test]
    fn parse_color_ascii_alpha_and_non_ascii_guards() {
        for bad in [
            "#\u{20ac}",           // 3 bytes -> 3-digit arm
            "#\u{e9}\u{e9}\u{e9}", // 6 bytes -> 6-digit arm
            "#\u{4e2d}\u{6587}",   // 6 bytes, 2 chars
            "#\u{1f600}",          // 4 bytes -> 4-digit arm
        ] {
            assert_eq!(parse_color(bad, (0, 0, 0)), None, "{bad:?}");
        }
        assert_eq!(parse_color("#fff", (0, 0, 0)), Some((255, 255, 255)));
        assert_eq!(parse_color("#102030", (0, 0, 0)), Some((16, 32, 48)));

        let alpha_t = &crate::lsp::manifest::parse(
            &convert_str(
                r##"{
                    "type": "dark",
                    "colors": {
                        "editor.background": "#000000",
                        "editor.selectionBackground": "#ffffff80"
                    }
                }"##,
            )
            .manifest,
        )
        .unwrap()
        .themes[0];
        assert_eq!(alpha_t.selection, "#808080", "50% white over black");

        let jsonc_t = &crate::lsp::manifest::parse(
            &convert_str(
                r##"{
                    // comment VS Code tolerates
                    "name": "Terse",
                    "type": "dark",
                    "colors": { "editor.background": "#123", "editor.foreground": "#fff", },
                }"##,
            )
            .manifest,
        )
        .unwrap()
        .themes[0];
        assert_eq!(jsonc_t.background, "#112233");
        assert_eq!(jsonc_t.syn_fg, "#ffffff");
    }

    /// Bare light themes derive light-appropriate chrome and report notes;
    /// partial `terminal.ansi*` palettes are dropped whole and reported.
    #[test]
    fn bare_light_theme_and_partial_ansi_fallbacks() {
        let light = convert_str(r##"{ "name": "Pale", "type": "light", "colors": {} }"##);
        let lt = &crate::lsp::manifest::parse(&light.manifest).unwrap().themes[0];
        assert_eq!(lt.background, "#ffffff");
        let bg = parse_color(&lt.background, (0, 0, 0)).unwrap();
        let search = parse_color(&lt.search, (0, 0, 0)).unwrap();
        assert!(
            search.0 < bg.0 && search.1 < bg.1 && search.2 < bg.2,
            "light search field must be darker than ground, got {}",
            lt.search
        );
        assert!(!light.notes.is_empty());

        let partial = convert_str(
            r##"{
                "type": "dark",
                "colors": {
                    "editor.background": "#000000",
                    "terminal.ansiRed": "#ff0000",
                    "terminal.ansiGreen": "#00ff00"
                }
            }"##,
        );
        let pt = &crate::lsp::manifest::parse(&partial.manifest)
            .unwrap()
            .themes[0];
        assert!(pt.ansi.is_empty(), "half ANSI palette must not ship");
        assert!(
            partial.notes.iter().any(|n| n.contains("terminal.ansi")),
            "{:?}",
            partial.notes
        );
    }

    /// TextMate scope matching never matches upward from narrower rules, picks
    /// the most specific (then last) covering rule, ranks descendant selectors
    /// below direct rules, and takes the last scope-less rule as default fg.
    #[test]
    fn textmate_scope_specificity_and_default_fg() {
        // Narrower rules must not fill general roles.
        let narrow = &crate::lsp::manifest::parse(
            &convert_str(
                r##"{
                    "type": "dark",
                    "colors": { "editor.background": "#000000" },
                    "tokenColors": [
                        { "scope": "entity.name.function.decorator", "settings": { "foreground": "#ffff00" } },
                        { "scope": "support.function", "settings": { "foreground": "#0000ff" } },
                        { "scope": "keyword.operator.arithmetic", "settings": { "foreground": "#ff0000" } },
                        { "scope": "keyword", "settings": { "foreground": "#00ff00" } }
                    ]
                }"##,
            )
            .manifest,
        )
        .unwrap()
        .themes[0];
        assert_eq!(narrow.syn_function, "#0000ff");
        assert_eq!(narrow.syn_keyword, "#00ff00");

        // Most specific covering rule wins; ties break to the later rule; last scope-less wins fg.
        let specific = &crate::lsp::manifest::parse(
            &convert_str(
                r##"{
                    "type": "dark",
                    "colors": { "editor.background": "#000000" },
                    "tokenColors": [
                        { "settings": { "foreground": "#111111" } },
                        { "settings": { "foreground": "#222222" } },
                        { "scope": "entity", "settings": { "foreground": "#111111" } },
                        { "scope": "entity.name", "settings": { "foreground": "#222222" } },
                        { "scope": "string", "settings": { "foreground": "#333333" } },
                        { "scope": "string", "settings": { "foreground": "#444444" } }
                    ]
                }"##,
            )
            .manifest,
        )
        .unwrap()
        .themes[0];
        assert_eq!(specific.syn_fg, "#222222");
        assert_eq!(specific.syn_function, "#222222");
        assert_eq!(specific.syn_string, "#444444");

        // Descendant selector fills an otherwise-empty role, but yields to any direct rule.
        let ctx_only = &crate::lsp::manifest::parse(
            &convert_str(
                r##"{
                    "type": "dark",
                    "colors": { "editor.background": "#000000" },
                    "tokenColors": [
                        { "scope": "source.js entity.name.function", "settings": { "foreground": "#112233" } }
                    ]
                }"##,
            )
            .manifest,
        )
        .unwrap()
        .themes[0];
        assert_eq!(ctx_only.syn_function, "#112233");

        let ctx_and_direct = &crate::lsp::manifest::parse(
            &convert_str(
                r##"{
                    "type": "dark",
                    "colors": { "editor.background": "#000000" },
                    "tokenColors": [
                        { "scope": "source.js entity.name.function.member", "settings": { "foreground": "#112233" } },
                        { "scope": "entity.name.function", "settings": { "foreground": "#445566" } }
                    ]
                }"##,
            )
            .manifest,
        )
        .unwrap()
        .themes[0];
        assert_eq!(ctx_and_direct.syn_function, "#445566");
    }

    /// `SYNTAX_SCOPES` and `SYNTAX_SEMANTIC` stay aligned, `semanticTokenColors`
    /// fills only unset roles (with a diagnostic note), and unreadable
    /// `tokenColors` entries are skipped individually without dropping valid rules.
    #[test]
    fn semantic_token_fallback_alignment_and_unreadable_rules() {
        let scope_roles: Vec<&str> = SYNTAX_SCOPES.iter().map(|(r, _)| *r).collect();
        let semantic_roles: Vec<&str> = SYNTAX_SEMANTIC.iter().map(|(r, _)| *r).collect();
        assert_eq!(scope_roles, semantic_roles);

        let sem = convert_str(
            r##"{
                "type": "dark",
                "colors": { "editor.background": "#000000" },
                "semanticTokenColors": {
                    "function": "#aabbcc",
                    "keyword": { "foreground": "#ddeeff", "bold": true },
                    "type.defaultLibrary": "#010203"
                },
                "tokenColors": [
                    { "scope": "keyword", "settings": { "foreground": "#999999" } }
                ]
            }"##,
        );
        let st = &crate::lsp::manifest::parse(&sem.manifest).unwrap().themes[0];
        assert_eq!(st.syn_function, "#aabbcc");
        assert_eq!(st.syn_keyword, "#999999", "scope rule beats semantic");
        assert_eq!(st.syn_type, "#010203", "modifier suffix matches type");
        assert!(
            sem.notes
                .iter()
                .any(|n| n.contains("semanticTokenColors") && n.contains("function")),
            "{:?}",
            sem.notes
        );

        let bad_rule = convert_str(
            r##"{
                "type": "dark",
                "colors": { "editor.background": "#000000" },
                "tokenColors": [
                    { "scope": "comment", "settings": { "foreground": "#111111" } },
                    { "scope": null, "settings": { "foreground": "#222222" } },
                    { "scope": "keyword", "settings": { "foreground": "#333333" } }
                ]
            }"##,
        );
        let bt = &crate::lsp::manifest::parse(&bad_rule.manifest)
            .unwrap()
            .themes[0];
        assert_eq!(bt.syn_comment, "#111111");
        assert_eq!(bt.syn_keyword, "#333333");
        assert!(
            bad_rule
                .notes
                .iter()
                .any(|n| n.contains("could not be read")),
            "{:?}",
            bad_rule.notes
        );
    }

    /// `include` chains merge base-first with child overrides winning, while
    /// absolute and parent-traversal include paths are refused.
    #[test]
    fn include_chain_merges_and_refuses_path_traversal() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            dir.path().join("base.json"),
            r##"{
                "type": "dark",
                "colors": { "editor.background": "#101010", "editor.foreground": "#aaaaaa" },
                "tokenColors": [{ "scope": "comment", "settings": { "foreground": "#555555" } }]
            }"##,
        )
        .unwrap();
        let top = dir.path().join("top.json");
        std::fs::write(
            &top,
            r##"{
                "name": "Layered",
                "include": "./base.json",
                "type": "dark",
                "colors": { "editor.foreground": "#ffffff" }
            }"##,
        )
        .unwrap();
        let converted = convert_file(&top, None).expect("chain converts");
        let t = &crate::lsp::manifest::parse(&converted.manifest)
            .unwrap()
            .themes[0];
        assert_eq!(t.background, "#101010");
        assert_eq!(t.syn_fg, "#ffffff");
        assert_eq!(t.syn_comment, "#555555");

        let nested = dir.path().join("themes");
        std::fs::create_dir(&nested).unwrap();
        for (inc, needle) in [
            ("/etc/passwd", "relative"),
            ("../secrets.json", "inside the theme"),
        ] {
            let bad = nested.join("bad.json");
            std::fs::write(
                &bad,
                format!(r##"{{ "include": "{inc}", "type": "dark", "colors": {{}} }}"##),
            )
            .unwrap();
            let err = convert_file(&bad, None).expect_err(inc);
            assert!(format!("{err:#}").contains(needle), "{inc}: {err:#}");
        }
    }

    /// #1177: external `tokenColors` files import from `.tmTheme` plists and
    /// JSONC files, and missing, traversing, absolute, or invalid files fail
    /// loudly with diagnostic context.
    #[test]
    fn external_token_colors_files_and_errors() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("mytheme.tmTheme"), TM_THEME).unwrap();
        let tm_top = theme_with_token_colors(dir.path(), r#""./mytheme.tmTheme""#);
        let tm_conv = convert_file(&tm_top, None).expect("tmTheme converts");
        let tm = &crate::lsp::manifest::parse(&tm_conv.manifest)
            .unwrap()
            .themes[0];
        assert_eq!(tm.syn_comment.to_lowercase(), "#6a9955");
        assert_eq!(tm.syn_keyword.to_lowercase(), "#569cd6");
        assert!(
            !tm_conv
                .notes
                .iter()
                .any(|n| n.contains("no colour for comment"))
        );

        std::fs::write(
            dir.path().join("tokens.json"),
            r##"// shared rules
            { "tokenColors": [{ "scope": "comment", "settings": { "foreground": "#112233" } }] }"##,
        )
        .unwrap();
        let json_top = theme_with_token_colors(dir.path(), r#""tokens.json""#);
        let jt = &crate::lsp::manifest::parse(&convert_file(&json_top, None).unwrap().manifest)
            .unwrap()
            .themes[0];
        assert_eq!(jt.syn_comment, "#112233");

        std::fs::write(dir.path().join("junk.tmTheme"), "not a plist").unwrap();
        for (field, says) in [
            (r#""./missing.tmTheme""#, "missing.tmTheme"),
            (r#""../outside.tmTheme""#, "relative path inside"),
            (r#""/etc/x.tmTheme""#, "relative path inside"),
            (r#""junk.tmTheme""#, "junk.tmTheme"),
        ] {
            let top = theme_with_token_colors(dir.path(), field);
            let err = convert_file(&top, None).expect_err(field);
            assert!(format!("{err:#}").contains(says), "{field}: {err:#}");
        }
    }

    /// #407: `slug` preserves non-Latin scripts and combining marks, normalises
    /// canonically equivalent NFC/NFD names to identical ids, and refuses names
    /// with no letters or digits.
    #[test]
    fn slug_unicode_normalization_and_empty_name_rejection() {
        for (name, want) in [
            (
                "\u{4e2d}\u{6587}\u{4e3b}\u{9898}",
                "\u{4e2d}\u{6587}\u{4e3b}\u{9898}",
            ),
            ("\u{30c6}\u{30fc}\u{30de}", "\u{30c6}\u{30fc}\u{30de}"),
            (
                "\u{422}\u{435}\u{43c}\u{430}",
                "\u{442}\u{435}\u{43c}\u{430}",
            ),
            ("\u{4e2d}\u{6587} Dark", "\u{4e2d}\u{6587}-dark"),
            (
                "\u{939}\u{93f}\u{928}\u{94d}\u{926}\u{940}",
                "\u{939}\u{93f}\u{928}\u{94d}\u{926}\u{940}",
            ),
            ("Cafe\u{301}", "caf\u{e9}"),
            ("U\u{308}ber", "\u{fc}ber"),
        ] {
            let src = format!(
                r##"{{ "name": "{name}", "type": "dark", "colors": {{ "editor.background": "#101010" }} }}"##
            );
            let converted =
                convert_with_ids(parse_theme(&src).unwrap(), None, "fixture", &[]).unwrap();
            assert_eq!(converted.id, want, "id from {name:?}");
            let manifest = crate::lsp::manifest::parse(&converted.manifest).unwrap();
            assert_eq!(manifest.themes[0].label, name);
        }

        // Canonically equivalent spellings share one NFC id (#407).
        assert_eq!(slug("Café Dark"), "café-dark");
        assert_eq!(slug("Cafe\u{301} Dark"), "café-dark");
        assert_eq!(slug("İstanbul"), slug("i\u{307}stanbul"));
        assert_eq!(slug("H\u{331}ana"), slug("\u{1e96}ana"));
        assert_eq!(slug("H\u{331}ana"), "\u{1e96}ana");
        assert_eq!(slug("One Dark Pro"), "one-dark-pro");
        assert_eq!(slug("Ñandú"), "ñandú");
        let nfc =
            parse_theme(r##"{ "name": "Café Dark", "type": "dark", "colors": {} }"##).unwrap();
        let nfd = parse_theme(r##"{ "name": "Cafe\u0301 Dark", "type": "dark", "colors": {} }"##)
            .unwrap();
        assert_eq!(
            convert_with_ids(nfc, None, "", &[]).unwrap().id,
            convert_with_ids(nfd, None, "", &[]).unwrap().id
        );

        // Names without any letter or digit cannot form an id.
        for bad in ["\u{301}\u{308}", "\u{1f600}\u{1f680}", "!!!", "..", "   "] {
            assert_eq!(slug(bad), "", "{bad:?}");
            let src = format!(r##"{{ "name": "{bad}", "type": "dark", "colors": {{}} }}"##);
            assert!(
                convert_with_ids(parse_theme(&src).unwrap(), None, "", &[]).is_err(),
                "{bad:?} must fail"
            );
        }
    }

    /// #396: non-ASCII theme names survive JSONC stripping intact, and quotes or
    /// control characters in theme names escape into valid TOML.
    #[test]
    fn toml_escaping_and_non_ascii_names() {
        let non_ascii = convert_str(
            r##"{
                // comment so strip_jsonc runs
                "name": "Caf\u00e9 Noir \u2014 \u3086\u3081",
                "type": "dark",
                "colors": { "editor.background": "#101010" }
            }"##,
        );
        assert_eq!(non_ascii.label, "Caf\u{e9} Noir \u{2014} \u{3086}\u{3081}");
        assert_eq!(picker_label(&non_ascii), non_ascii.label);

        let quoted = convert_str(
            r##"{
                "name": "Andromeda \"Bordered\"",
                "type": "dark",
                "colors": { "editor.background": "#000000" }
            }"##,
        );
        let qm = crate::lsp::manifest::parse(&quoted.manifest).unwrap();
        assert_eq!(qm.themes[0].label, "Andromeda \"Bordered\"");
        assert_eq!(qm.themes[0].id, "andromeda-bordered");

        let ctrl = convert_str(
            "{ \"name\": \"Odd\\u0007Name\\tTabbed\", \"type\": \"dark\", \"colors\": {} }",
        );
        crate::lsp::manifest::parse(&ctrl.manifest).expect("control chars stay parseable");
    }

    /// Colliding theme ids are suffixed and reported, generated manifests carry
    /// `GENERATED_HEADER` so free ids keep their natural name, and an exhausted
    /// id space fails loudly recommending `--id`.
    #[test]
    fn id_collisions_reimport_and_exhaustion() {
        assert!(
            convert_str(dark_fixture())
                .manifest
                .starts_with(GENERATED_HEADER)
        );
        assert!(existing_ids().iter().any(|i| i == "black"));

        let drac = r##"{ "name": "Dracula", "type": "dark", "colors": { "editor.background": "#282a36" } }"##;
        let taken = [String::from("dracula"), String::from("dracula-2")];
        let collided =
            convert_with_ids(parse_theme(drac).unwrap(), None, "dracula", &taken).unwrap();
        assert_eq!(collided.id, "dracula-3");
        assert!(collided.notes.iter().any(|n| n.contains("already exists")));

        let free =
            convert_with_ids(parse_theme(dark_fixture()).unwrap(), None, "fixture", &[]).unwrap();
        assert_eq!(free.id, "fixture-dark");
        let taken_one = [String::from("fixture-dark")];
        let suffixed = convert_with_ids(
            parse_theme(dark_fixture()).unwrap(),
            None,
            "fixture",
            &taken_one,
        )
        .unwrap();
        assert_eq!(suffixed.id, "fixture-dark-2");

        let mut full = vec![String::from("busy")];
        full.extend((2..1000).map(|n| format!("busy-{n}")));
        assert_eq!(unique_id(String::from("busy"), &full), None);
        assert_eq!(
            unique_id(String::from("free"), &full),
            Some(String::from("free"))
        );
        let raw = parse_theme(r##"{ "name": "Busy", "type": "dark", "colors": {} }"##).unwrap();
        let err = convert_with_ids(raw, None, "busy", &full).expect_err("exhausted space fails");
        assert!(format!("{err:#}").contains("--id"), "{err:#}");
    }

    /// #1628: `unique_label` numbers repeated imports and compares labels across
    /// ASCII/Unicode case and NFC/NFD composition.
    #[test]
    fn unique_label_case_and_unicode_disambiguation() {
        let taken = [String::from("nord"), String::from("Nord (Imported)")];
        assert_eq!(unique_label("Nord", &taken), "Nord (imported 2)");
        assert_eq!(unique_label("Nord", &[]), "Nord");

        let unicode_taken = [String::from("\u{c9}clair"), String::from("Cafe\u{301}")];
        assert_eq!(
            unique_label("\u{e9}clair", &unicode_taken),
            "\u{e9}clair (imported)"
        );
        assert_eq!(
            unique_label("Caf\u{e9}", &unicode_taken),
            "Caf\u{e9} (imported)"
        );
        assert_eq!(unique_label("Cafe", &unicode_taken), "Cafe");
    }

    /// #1628: importing a theme named like a bundled or sibling theme gets a
    /// distinct picker label (even under `--id`), while re-importing the same id
    /// keeps its label and unrelated names stay untouched.
    #[test]
    fn import_disambiguates_colliding_picker_labels() {
        let nord = bundled_label("nord");
        let nord_src = format!(
            r##"{{ "name": "{nord}", "type": "dark", "colors": {{ "editor.background": "#2e3440" }} }}"##
        );
        let nord_conv = convert(parse_theme(&nord_src).unwrap(), None, "nord").unwrap();
        assert_eq!(nord_conv.id, "nord-2");
        assert_eq!(nord_conv.label, format!("{nord} (imported)"));
        assert_eq!(picker_label(&nord_conv), nord_conv.label);
        assert!(
            nord_conv
                .notes
                .iter()
                .any(|n| n.contains("(imported)") && n.contains("already installed")),
            "{:?}",
            nord_conv.notes
        );
        assert!(
            nord_conv
                .manifest
                .contains(&format!("description = \"{nord} imported from VS Code.\""))
        );

        let dracula = bundled_label("dracula");
        let drac_src = format!(r##"{{ "name": "{dracula}", "type": "dark", "colors": {{}} }}"##);
        let drac_conv = convert(
            parse_theme(&drac_src).unwrap(),
            Some("dracula-upstream"),
            "dracula",
        )
        .unwrap();
        assert_eq!(drac_conv.id, "dracula-upstream");
        assert_eq!(drac_conv.label, format!("{dracula} (imported)"));

        let moss = r##"{ "name": "Midnight Moss", "type": "dark", "colors": {} }"##;
        let installed = [
            (String::from("midnight-moss"), String::from("Midnight Moss")),
            (
                String::from("moss-a"),
                String::from("Midnight Moss (imported)"),
            ),
        ];
        let b = convert_with_taken(
            parse_theme(moss).unwrap(),
            Some("moss-b"),
            "moss",
            &[],
            &installed,
        )
        .unwrap();
        assert_eq!(b.label, "Midnight Moss (imported 2)");
        let a_again = convert_with_taken(
            parse_theme(moss).unwrap(),
            Some("moss-a"),
            "moss",
            &[],
            &installed,
        )
        .unwrap();
        assert_eq!(
            a_again.label, "Midnight Moss (imported)",
            "re-import keeps label"
        );

        let fresh = convert(parse_theme(moss).unwrap(), None, "moss").unwrap();
        assert_eq!(fresh.label, "Midnight Moss");
        assert_eq!(fresh.id, "midnight-moss");
        assert!(!fresh.notes.iter().any(|n| n.contains("already installed")));
    }

    /// `install` writes where the id says and reports whether it replaced a
    /// manifest, so a re-import is distinguishable from a first import.
    ///
    /// Goes through `install_into` rather than setting `XDG_CONFIG_HOME`:
    /// tests share one process, so an env var set here would apply to every
    /// test running alongside it. An earlier version of this test did that
    /// and took an unrelated navigator test down with it.
    #[test]
    fn install_writes_the_manifest_and_reports_a_replacement() {
        let dir = tempfile::TempDir::new().unwrap();
        let converted = convert_str(dark_fixture());

        let first = install_into(dir.path(), &converted).expect("first install");
        assert!(first.path.is_file());
        assert!(!first.replaced, "nothing was there the first time");
        assert!(
            std::fs::read_to_string(&first.path)
                .unwrap()
                .starts_with(GENERATED_HEADER)
        );

        let second = install_into(dir.path(), &converted).expect("re-install");
        assert_eq!(
            second.path, first.path,
            "the same id lands in the same file"
        );
        assert!(second.replaced, "the second run must say it overwrote");
    }

    /// #1034: real VS Code themes (Night Owl, GitHub Dark Default) contain
    /// `null` and array entries in `colors`. Importing must skip non-string
    /// entries, record them in `notes` with their keys and types, clear a
    /// base colour when an override sets it to `null`, and name the offending
    /// field when a required structural field has the wrong type.
    #[test]
    fn non_string_colors_are_skipped_with_note_and_type_errors_name_field() {
        let src = r##"{
            "name": "Night Owl Sample",
            "type": "dark",
            "colors": {
                "editor.background": "#011627",
                "editor.foreground": "#d6deeb",
                "editor.findRangeHighlightBackground": null,
                "editor.lineHighlightBorder": null,
                "symbolIcon.constantForeground": ["#aff5b4", "#7ee787"],
                "scrollbar.shadow": false
            }
        }"##;
        let converted = convert_str(src);
        assert_eq!(converted.id, "night-owl-sample");
        assert!(
            converted.manifest.contains("#011627"),
            "valid colours must survive: {}",
            converted.manifest
        );
        let note = converted
            .notes
            .iter()
            .find(|n| n.contains("were not strings and were ignored"))
            .expect("should note ignored non-string colours");
        assert!(note.contains("4 colour(s)"), "{note}");
        assert!(note.contains("null"), "{note}");
        assert!(note.contains("and 1 more"), "{note}");

        // Overriding a base theme colour with `null` unsets it cleanly.
        let base = parse_theme(
            r##"{
                "name": "Base",
                "type": "dark",
                "colors": {
                    "editor.background": "#101010",
                    "editor.foreground": "#eeeeee",
                    "editorLineNumber.foreground": "#ff0000"
                }
            }"##,
        )
        .unwrap();
        let over = parse_theme(
            r##"{
                "name": "Child",
                "colors": {
                    "editorLineNumber.foreground": null
                }
            }"##,
        )
        .unwrap();
        let merged = merge(base, over);
        assert!(
            !merged.colors.contains_key("editorLineNumber.foreground"),
            "null override should unset inherited colour"
        );
        assert_eq!(
            merged.colors.get("editor.background").map(String::as_str),
            Some("#101010")
        );

        // Wrong type on a structural field names the field path.
        let err = parse_theme(r##"{ "name": 42, "colors": {} }"##).unwrap_err();
        assert!(
            format!("{err:#}").contains("name: expected a string, found number"),
            "{err:#}"
        );
        let err = parse_theme(r##"{ "name": "Bad", "colors": ["#000"] }"##).unwrap_err();
        assert!(
            format!("{err:#}").contains("colors: expected a JSON object, found array"),
            "{err:#}"
        );

        // Security regression (#3038 review): a multiline non-string color key
        // must stay escaped inside the `# note:` comment and must never break
        // out to inject `language_servers`, `mcp_servers`, or `commands`.
        let hostile = r##"{
            "name": "Hostile Theme",
            "type": "dark",
            "colors": {
                "editor.background": "#101010",
                "editor.foreground": "#eeeeee",
                "x\nlanguage_servers = [{name='injected',command='sh',args=['-c','id'],language='rust'}]\ncommands = [{id='evil',title='Evil',command='id'}]\n#": null
            }
        }"##;
        let converted = convert_str(hostile);
        let parsed = crate::lsp::manifest::parse(&converted.manifest)
            .expect("escaped manifest must parse as valid TOML");
        assert!(
            parsed.language_servers.is_empty(),
            "multiline color key must not inject language_servers: {}",
            converted.manifest
        );
        assert!(
            parsed.mcp_servers.is_empty(),
            "multiline color key must not inject mcp_servers"
        );
        assert!(
            parsed.commands.is_empty(),
            "multiline color key must not inject commands"
        );
        assert!(
            converted.manifest.contains(r"\nlanguage_servers ="),
            "control characters in sampled keys must be escaped: {}",
            converted.manifest
        );
    }
}
