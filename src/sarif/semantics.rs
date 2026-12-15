//! The SARIF 2.1.0 rules a viewer applies on top of the raw objects.
//!
//! Each function cites the spec section it implements, since the defaults are
//! easy to get subtly wrong: a result with no `level` is not necessarily a
//! warning, and a result with suppressions is not necessarily suppressed.

use super::model::{
    Message, MultiformatMessageString, ReportingDescriptor, Run, SarifResult, ToolComponent,
};

/// §3.27.10 `level`, after defaulting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    Error,
    Warning,
    Note,
    None,
}

impl Level {
    pub fn parse(s: &str) -> Option<Level> {
        match s {
            "error" => Some(Level::Error),
            "warning" => Some(Level::Warning),
            "note" => Some(Level::Note),
            "none" => Some(Level::None),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warning => "warning",
            Level::Note => "note",
            Level::None => "none",
        }
    }
}

/// §3.27.9 `kind`, after defaulting (absent means `fail`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Fail,
    Pass,
    Open,
    Review,
    NotApplicable,
    Informational,
}

impl Kind {
    pub fn parse(s: &str) -> Option<Kind> {
        match s {
            "fail" => Some(Kind::Fail),
            "pass" => Some(Kind::Pass),
            "open" => Some(Kind::Open),
            "review" => Some(Kind::Review),
            "notApplicable" => Some(Kind::NotApplicable),
            "informational" => Some(Kind::Informational),
            _ => None,
        }
    }
}

/// §3.27.24 `baselineState`; `Unspecified` when the log carries none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BaselineState {
    New,
    Unchanged,
    Updated,
    Absent,
    Unspecified,
}

/// §3.27.23 / §3.35.3: what a result's `suppressions` array amounts to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SuppressionState {
    /// `suppressions` absent: the producer does not track suppression.
    Unknown,
    /// Present and empty, or every entry rejected.
    NotSuppressed,
    /// At least one entry is still under review.
    UnderReview,
    /// Every entry accepted (a missing `status` means accepted).
    Suppressed,
}

pub fn result_kind(result: &SarifResult) -> Kind {
    result
        .kind
        .as_deref()
        .and_then(Kind::parse)
        .unwrap_or(Kind::Fail)
}

/// §3.27.10: `level` if given; otherwise `none` for a non-`fail` kind; else
/// the rule's `defaultConfiguration.level`; else `warning`.
pub fn effective_level(result: &SarifResult, rule: Option<&ReportingDescriptor>) -> Level {
    if let Some(level) = result.level.as_deref().and_then(Level::parse) {
        return level;
    }
    if result_kind(result) != Kind::Fail {
        return Level::None;
    }
    rule.and_then(|r| r.default_configuration.as_ref())
        .and_then(|c| c.level.as_deref())
        .and_then(Level::parse)
        .unwrap_or(Level::Warning)
}

pub fn baseline_state(result: &SarifResult) -> BaselineState {
    match result.baseline_state.as_deref() {
        Some("new") => BaselineState::New,
        Some("unchanged") => BaselineState::Unchanged,
        Some("updated") => BaselineState::Updated,
        Some("absent") => BaselineState::Absent,
        _ => BaselineState::Unspecified,
    }
}

pub fn suppression_state(result: &SarifResult) -> SuppressionState {
    let Some(list) = result.suppressions.as_ref() else {
        return SuppressionState::Unknown;
    };
    let mut accepted = false;
    for s in list {
        match s.status.as_deref() {
            Some("underReview") => return SuppressionState::UnderReview,
            Some("rejected") => {}
            _ => accepted = true,
        }
    }
    if accepted {
        SuppressionState::Suppressed
    } else {
        SuppressionState::NotSuppressed
    }
}

/// The tool component a result's rule lives in: `rule.toolComponent` picks an
/// extension by index, guid or name; everything else is the driver.
pub fn rule_component<'a>(run: &'a Run, result: &SarifResult) -> &'a ToolComponent {
    let Some(tc) = result.rule.as_ref().and_then(|r| r.tool_component.as_ref()) else {
        return &run.tool.driver;
    };
    let driver = &run.tool.driver;
    let ext = &run.tool.extensions;
    if let Some(i) = tc.index {
        return usize::try_from(i)
            .ok()
            .and_then(|i| ext.get(i))
            .unwrap_or(driver);
    }
    if let Some(g) = tc.guid.as_deref() {
        if driver.guid.as_deref() == Some(g) {
            return driver;
        }
        if let Some(e) = ext.iter().find(|e| e.guid.as_deref() == Some(g)) {
            return e;
        }
    }
    if let Some(n) = tc.name.as_deref()
        && driver.name != n
        && let Some(e) = ext.iter().find(|e| e.name == n)
    {
        return e;
    }
    driver
}

/// §3.27.5–7, §3.52.3–5: resolve the rule by index first, then by id. A
/// hierarchical id (`CA2000/1`) falls back to its leading components.
pub fn rule_for<'a>(run: &'a Run, result: &SarifResult) -> Option<&'a ReportingDescriptor> {
    let rules = &rule_component(run, result).rules;
    let index = result
        .rule
        .as_ref()
        .and_then(|r| r.index)
        .or(result.rule_index)
        .and_then(|i| usize::try_from(i).ok());
    if let Some(rule) = index.and_then(|i| rules.get(i)) {
        return Some(rule);
    }
    let id = result
        .rule_id
        .as_deref()
        .or_else(|| result.rule.as_ref().and_then(|r| r.id.as_deref()))?;
    let mut candidate = id;
    loop {
        if let Some(rule) = rules.iter().find(|r| r.id == candidate) {
            return Some(rule);
        }
        candidate = &candidate[..candidate.rfind('/')?];
    }
}

/// The rule id to display: `ruleId`, else `rule.id`, else the resolved rule's id.
pub fn rule_id(run: &Run, result: &SarifResult) -> Option<String> {
    result
        .rule_id
        .clone()
        .or_else(|| result.rule.as_ref().and_then(|r| r.id.clone()))
        .or_else(|| rule_for(run, result).map(|r| r.id.clone()))
}

fn lookup<'a>(
    id: &str,
    rule: Option<&'a ReportingDescriptor>,
    component: Option<&'a ToolComponent>,
) -> Option<&'a MultiformatMessageString> {
    rule.and_then(|r| r.message_strings.get(id))
        .or_else(|| component.and_then(|c| c.global_message_strings.get(id)))
}

/// §3.11.7–11: the plain text of a message. `text` wins; otherwise `id` is
/// looked up in the rule's `messageStrings`, then the component's
/// `globalMessageStrings`. `{n}` placeholders take `arguments[n]`; `{{` and
/// `}}` are literal braces.
pub fn message_text(
    msg: &Message,
    rule: Option<&ReportingDescriptor>,
    component: Option<&ToolComponent>,
) -> String {
    let template = msg.text.clone().or_else(|| {
        let id = msg.id.as_deref()?;
        Some(
            lookup(id, rule, component)
                .map(|m| m.text.clone())
                .unwrap_or_else(|| id.to_string()),
        )
    });
    substitute(&template.unwrap_or_default(), &msg.arguments)
}

/// Like [`message_text`] but preferring `markdown` where the source has one.
pub fn message_markdown(
    msg: &Message,
    rule: Option<&ReportingDescriptor>,
    component: Option<&ToolComponent>,
) -> String {
    if let Some(md) = &msg.markdown {
        return substitute(md, &msg.arguments);
    }
    if msg.text.is_none()
        && let Some(found) = msg.id.as_deref().and_then(|id| lookup(id, rule, component))
        && let Some(md) = &found.markdown
    {
        return substitute(md, &msg.arguments);
    }
    message_text(msg, rule, component)
}

/// §3.11.5: replace `{n}` with `args[n]`; `{{`/`}}` are literal braces. A
/// placeholder with no matching argument is left as written.
fn substitute(template: &str, args: &[String]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            out.push_str(&tail[..1]);
            rest = &tail[2..];
            continue;
        }
        if tail.starts_with('{')
            && let Some(close) = tail.find('}')
            && let Ok(n) = tail[1..close].parse::<usize>()
            && let Some(arg) = args.get(n)
        {
            out.push_str(arg);
            rest = &tail[close + 1..];
            continue;
        }
        out.push_str(&tail[..1]);
        rest = &tail[1..];
    }
    out.push_str(rest);
    out
}

/// A piece of message text: plain, or an embedded link (§3.11.6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Text(String),
    /// `[text](n)`: a link to the location whose `id` is `n` in this result's
    /// `relatedLocations` (or `locations`).
    LocationLink {
        text: String,
        id: i64,
    },
    /// `[text](uri)` for any other target.
    UriLink {
        text: String,
        uri: String,
    },
}

/// Split message text into plain runs and embedded links. `\[` and `\]` are
/// literal brackets and never start or end a link.
pub fn segments(text: &str) -> Vec<Segment> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' if matches!(chars.get(i + 1), Some('[' | ']')) => {
                plain.push(chars[i + 1]);
                i += 2;
            }
            '[' => match parse_link(&chars, i) {
                Some((seg, next)) => {
                    if !plain.is_empty() {
                        out.push(Segment::Text(std::mem::take(&mut plain)));
                    }
                    out.push(seg);
                    i = next;
                }
                None => {
                    plain.push('[');
                    i += 1;
                }
            },
            c => {
                plain.push(c);
                i += 1;
            }
        }
    }
    if !plain.is_empty() {
        out.push(Segment::Text(plain));
    }
    out
}

/// Parse `[text](target)` starting at the `[` at `open`; returns the segment
/// and the index just past `)`.
fn parse_link(chars: &[char], open: usize) -> Option<(Segment, usize)> {
    let mut text = String::new();
    let mut i = open + 1;
    loop {
        match chars.get(i)? {
            '\\' if matches!(chars.get(i + 1), Some('[' | ']')) => {
                text.push(chars[i + 1]);
                i += 2;
            }
            '[' => return None,
            ']' => break,
            c => {
                text.push(*c);
                i += 1;
            }
        }
    }
    if chars.get(i + 1) != Some(&'(') {
        return None;
    }
    let start = i + 2;
    let close = start + chars[start..].iter().position(|&c| c == ')')?;
    let target: String = chars[start..close].iter().collect();
    if target.is_empty() {
        return None;
    }
    let seg = match target.parse::<i64>() {
        Ok(id) => Segment::LocationLink { text, id },
        Err(_) => Segment::UriLink { text, uri: target },
    };
    Some((seg, close + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sarif::model::SarifLog;

    fn run(json: &str) -> Run {
        let log: SarifLog = serde_json::from_str(json).unwrap();
        log.runs.into_iter().next().unwrap()
    }

    fn result(json: &str) -> SarifResult {
        serde_json::from_str(json).unwrap()
    }

    fn rule_with_default(level: &str) -> ReportingDescriptor {
        serde_json::from_str(&format!(
            r#"{{"id":"R1","defaultConfiguration":{{"level":"{level}"}}}}"#
        ))
        .unwrap()
    }

    // ── kind / level ────────────────────────────────────────────────────

    /// Verify `result_kind` defaulting and `effective_level` precedence (§3.27.9–10).
    #[test]
    fn effective_level_and_kind() {
        for (label, json, want) in [
            ("default fail", "{}", Kind::Fail),
            ("open", r#"{"kind":"open"}"#, Kind::Open),
            (
                "notApplicable",
                r#"{"kind":"notApplicable"}"#,
                Kind::NotApplicable,
            ),
        ] {
            assert_eq!(result_kind(&result(json)), want, "{label}");
        }

        let err_rule = rule_with_default("error");
        for (label, json, rule, want) in [
            (
                "explicit level wins",
                r#"{"level":"note"}"#,
                Some(&err_rule),
                Level::Note,
            ),
            (
                "missing level takes rule default",
                "{}",
                Some(&err_rule),
                Level::Error,
            ),
            (
                "missing level without rule is warning",
                "{}",
                None,
                Level::Warning,
            ),
            (
                "non-fail kind without level is none",
                r#"{"kind":"pass"}"#,
                Some(&err_rule),
                Level::None,
            ),
            (
                "unrecognised level falls through to default",
                r#"{"level":"critical"}"#,
                None,
                Level::Warning,
            ),
        ] {
            assert_eq!(effective_level(&result(json), rule), want, "{label}");
        }
    }

    /// Verify `baseline_state` and `suppression_state` classification (§3.27.23–24, §3.35.3).
    #[test]
    fn baseline_and_suppression_states() {
        assert_eq!(baseline_state(&result("{}")), BaselineState::Unspecified);
        for (s, want) in [
            ("new", BaselineState::New),
            ("unchanged", BaselineState::Unchanged),
            ("updated", BaselineState::Updated),
            ("absent", BaselineState::Absent),
        ] {
            let r = result(&format!(r#"{{"baselineState":"{s}"}}"#));
            assert_eq!(baseline_state(&r), want, "{s}");
        }

        for (label, json, want) in [
            ("absent is unknown", "{}", SuppressionState::Unknown),
            (
                "empty is not suppressed",
                r#"{"suppressions":[]}"#,
                SuppressionState::NotSuppressed,
            ),
            (
                "missing status is accepted",
                r#"{"suppressions":[{"kind":"inSource"}]}"#,
                SuppressionState::Suppressed,
            ),
            (
                "underReview outranks accepted",
                r#"{"suppressions":[{"kind":"external","status":"accepted"},{"kind":"external","status":"underReview"}]}"#,
                SuppressionState::UnderReview,
            ),
            (
                "all rejected is not suppressed",
                r#"{"suppressions":[{"kind":"external","status":"rejected"}]}"#,
                SuppressionState::NotSuppressed,
            ),
            (
                // §3.35.3: a rejected suppression is not in force; an accepted one still is.
                "rejected plus accepted is suppressed",
                r#"{"suppressions":[{"kind":"external","status":"rejected"},{"kind":"inSource"}]}"#,
                SuppressionState::Suppressed,
            ),
        ] {
            assert_eq!(suppression_state(&result(json)), want, "{label}");
        }
    }

    // ── rule resolution ─────────────────────────────────────────────────

    const RULES: &str = r#"{"runs":[{"tool":{
        "driver":{"name":"d","rules":[{"id":"A1","name":"alpha"},{"id":"B2","name":"beta"}]},
        "extensions":[{"name":"ext","guid":"G-1","rules":[{"id":"X9","name":"ext-rule"}]}]
    }}]}"#;

    /// Verify `rule_for`, `rule_component`, and `rule_id` resolution across driver and extensions (§3.27.5–7, §3.52.3–5).
    #[test]
    fn rule_resolution() {
        let run = run(RULES);

        for (label, json, want_id, want_name, want_comp) in [
            (
                "ruleIndex beats ruleId",
                r#"{"ruleId":"ignored","ruleIndex":1}"#,
                Some("B2"),
                Some("beta"),
                "d",
            ),
            (
                "driver ruleId",
                r#"{"ruleId":"A1"}"#,
                Some("A1"),
                Some("alpha"),
                "d",
            ),
            (
                "hierarchical id falls back to parent",
                r#"{"ruleId":"A1/sub/leaf"}"#,
                Some("A1"),
                Some("alpha"),
                "d",
            ),
            (
                "extension by index",
                r#"{"rule":{"index":0,"toolComponent":{"index":0}}}"#,
                Some("X9"),
                Some("ext-rule"),
                "ext",
            ),
            (
                "extension by guid and id",
                r#"{"rule":{"id":"X9","toolComponent":{"guid":"G-1"}}}"#,
                Some("X9"),
                Some("ext-rule"),
                "ext",
            ),
            (
                "extension by name",
                r#"{"rule":{"id":"X9","toolComponent":{"name":"ext"}}}"#,
                Some("X9"),
                Some("ext-rule"),
                "ext",
            ),
            (
                "out-of-range index falls back to id",
                r#"{"ruleId":"A1","ruleIndex":99}"#,
                Some("A1"),
                Some("alpha"),
                "d",
            ),
            (
                "unknown rule is none",
                r#"{"ruleId":"ZZ"}"#,
                None,
                None,
                "d",
            ),
        ] {
            let r = result(json);
            let resolved = rule_for(&run, &r);
            assert_eq!(resolved.map(|d| d.id.as_str()), want_id, "{label}: id");
            assert_eq!(
                resolved.and_then(|d| d.name.as_deref()),
                want_name,
                "{label}: name"
            );
            assert_eq!(
                rule_component(&run, &r).name,
                want_comp,
                "{label}: component"
            );
        }

        // Display id prefers ruleId, then rule.id, then resolved rule id.
        for (label, json, want) in [
            ("explicit ruleId", r#"{"ruleId":"Q"}"#, Some("Q")),
            ("rule reference id", r#"{"rule":{"id":"R"}}"#, Some("R")),
            ("resolved from ruleIndex", r#"{"ruleIndex":0}"#, Some("A1")),
            ("none when absent", "{}", None),
        ] {
            assert_eq!(rule_id(&run, &result(json)).as_deref(), want, "{label}");
        }
    }

    // ── messages ────────────────────────────────────────────────────────

    fn msg(json: &str) -> Message {
        serde_json::from_str(json).unwrap()
    }

    /// Verify `{n}` placeholder substitution and `{{`/`}}` brace escaping (§3.11.5).
    #[test]
    fn message_substitution() {
        for (label, json, want) in [
            (
                "substitutes positional arguments",
                r#"{"text":"Variable '{0}' shadows '{1}'.","arguments":["x","y"]}"#,
                "Variable 'x' shadows 'y'.",
            ),
            (
                "doubled braces are literal",
                r#"{"text":"use {{0}} not {0}","arguments":["z"]}"#,
                "use {0} not z",
            ),
            (
                "missing argument leaves placeholder",
                r#"{"text":"a {0} b {3}","arguments":["x"]}"#,
                "a x b {3}",
            ),
        ] {
            assert_eq!(message_text(&msg(json), None, None), want, "{label}");
        }
    }

    /// Verify message id lookup in rule/global tables and markdown fallback (§3.11.7–11).
    #[test]
    fn message_lookup_and_markdown() {
        let rule: ReportingDescriptor = serde_json::from_str(
            r#"{"id":"R","messageStrings":{"default":{"text":"'{0}' is unused.","markdown":"`{0}` is unused."}}}"#,
        )
        .unwrap();
        let m = msg(r#"{"id":"default","arguments":["foo"]}"#);
        assert_eq!(message_text(&m, Some(&rule), None), "'foo' is unused.");
        assert_eq!(message_markdown(&m, Some(&rule), None), "`foo` is unused.");

        let comp: ToolComponent = serde_json::from_str(
            r#"{"name":"t","globalMessageStrings":{"g":{"text":"global {0}"}}}"#,
        )
        .unwrap();
        let empty_rule: ReportingDescriptor = serde_json::from_str(r#"{"id":"R"}"#).unwrap();
        let gm = msg(r#"{"id":"g","arguments":["hit"]}"#);
        assert_eq!(
            message_text(&gm, Some(&empty_rule), Some(&comp)),
            "global hit"
        );

        let plain = msg(r#"{"text":"plain"}"#);
        assert_eq!(message_markdown(&plain, None, None), "plain");
        let rich = msg(r#"{"text":"plain","markdown":"**rich**"}"#);
        assert_eq!(message_markdown(&rich, None, None), "**rich**");
        assert_eq!(message_text(&rich, None, None), "plain");

        let missing = msg(r#"{"id":"nowhere"}"#);
        assert_eq!(message_text(&missing, None, None), "nowhere");
    }

    // ── embedded links ──────────────────────────────────────────────────

    /// Verify embedded link parsing and bracket escaping in `segments` (§3.11.6).
    #[test]
    fn embedded_links() {
        for (label, input, want) in [
            (
                "plain text",
                "just text",
                vec![Segment::Text("just text".into())],
            ),
            (
                "location and URI links",
                "tainted by [this input](1) see [docs](https://x.y/z).",
                vec![
                    Segment::Text("tainted by ".into()),
                    Segment::LocationLink {
                        text: "this input".into(),
                        id: 1,
                    },
                    Segment::Text(" see ".into()),
                    Segment::UriLink {
                        text: "docs".into(),
                        uri: "https://x.y/z".into(),
                    },
                    Segment::Text(".".into()),
                ],
            ),
            (
                "escaped brackets are literal",
                r"array\[0\](1) is fine",
                vec![Segment::Text("array[0](1) is fine".into())],
            ),
            (
                "unclosed links stay text",
                "broken [link(1) and [x](",
                vec![Segment::Text("broken [link(1) and [x](".into())],
            ),
            (
                "escaped bracket inside link text",
                r"[a\]b](2)",
                vec![Segment::LocationLink {
                    text: "a]b".into(),
                    id: 2,
                }],
            ),
        ] {
            assert_eq!(segments(input), want, "{label}");
        }
    }
}
