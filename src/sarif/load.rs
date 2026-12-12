//! Parsing a SARIF log from text.
//!
//! Only SARIF 2.1.0 is accepted, identified by `version` or, when a producer
//! left that out, by a `$schema` naming 2.1.0. Anything else is refused with a
//! message that names what was found, so the user knows whether to upgrade the
//! producer or the file. A log written to one of the rtm.1 to rtm.4 release
//! candidates of 2.1.0 is upgraded in memory to the final format.

use super::model::SarifLog;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// Not JSON at all; `line`/`column` are 1-based, from the JSON parser.
    Json {
        line: usize,
        column: usize,
        message: String,
    },
    /// JSON, but not a SARIF log object (for example a top-level array).
    NotSarif(String),
    /// A SARIF log of a version other than 2.1.0.
    UnsupportedVersion(String),
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Json {
                line,
                column,
                message,
            } => write!(f, "invalid JSON at {line}:{column}: {message}"),
            LoadError::NotSarif(why) => write!(f, "not a SARIF log: {why}"),
            LoadError::UnsupportedVersion(v) => write!(
                f,
                "SARIF version {v} is not supported; only 2.1.0 logs can be opened"
            ),
        }
    }
}

pub fn parse_log(text: &str) -> Result<SarifLog, LoadError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value: serde_json::Value = serde_json::from_str(text).map_err(|e| LoadError::Json {
        line: e.line(),
        column: e.column(),
        message: e.to_string(),
    })?;
    let Some(obj) = value.as_object() else {
        return Err(LoadError::NotSarif(
            "the top level is not a JSON object".into(),
        ));
    };
    check_version(
        obj.get("version").and_then(|v| v.as_str()),
        obj.get("$schema").and_then(|v| v.as_str()),
    )?;
    let rtm = obj
        .get("$schema")
        .and_then(|v| v.as_str())
        .and_then(rtm_candidate);
    let mut value = value;
    drop_nulls(&mut value);
    if matches!(rtm, Some(1..=4)) {
        upgrade_rtm_1_to_4(&mut value);
    }
    serde_json::from_value(value).map_err(|e| LoadError::NotSarif(e.to_string()))
}

/// A `null` property means the property is absent, so drop every one
/// before typed parsing: serde's `default` covers a missing key but not an
/// explicit null. Array elements stay, so result indices keep matching the
/// file, and a property bag's contents stay, since there null is the
/// producer's own value.
fn drop_nulls(v: &mut serde_json::Value) {
    match v {
        serde_json::Value::Object(m) => {
            m.retain(|_, x| !x.is_null());
            for (k, x) in m.iter_mut() {
                if k != "properties" {
                    drop_nulls(x);
                }
            }
        }
        serde_json::Value::Array(a) => a.iter_mut().for_each(drop_nulls),
        _ => {}
    }
}

/// Which 2.1.0 release candidate a `$schema` URL names: 1 for
/// `.../sarif-2.1.0-rtm.1.json` or `http://json.schemastore.org/sarif-2.1.0-rtm.1`.
fn rtm_candidate(schema: &str) -> Option<u32> {
    let rest = &schema[schema.find("sarif-2.1.0-rtm.")? + "sarif-2.1.0-rtm.".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let tail = &rest[digits.len()..];
    if !(tail.is_empty() || tail == ".json") {
        return None;
    }
    digits.parse().ok()
}

/// The one change between the rtm.1 to rtm.4 candidates and the final
/// 2.1.0 format (oasis-tcs/sarif-spec#449, as the SARIF SDK's
/// PrereleaseCompatibilityTransformer applies it): a suppression's `state`
/// became `status`. A suppression that already has `status` keeps it.
fn upgrade_rtm_1_to_4(log: &mut serde_json::Value) {
    let runs = log.get_mut("runs").and_then(|r| r.as_array_mut());
    for run in runs.into_iter().flatten() {
        let results = run.get_mut("results").and_then(|r| r.as_array_mut());
        for result in results.into_iter().flatten() {
            let suppressions = result
                .get_mut("suppressions")
                .and_then(|s| s.as_array_mut());
            for s in suppressions.into_iter().flatten() {
                if let Some(obj) = s.as_object_mut()
                    && !obj.contains_key("status")
                    && let Some(state) = obj.remove("state")
                {
                    obj.insert("status".to_string(), state);
                }
            }
        }
    }
}

/// `version` decides when present. Without it, a `$schema` URL naming
/// `sarif-2.1.0` (including the `-rtm.N` release-candidate schemas that
/// shipped the final format) is taken as 2.1.0.
fn check_version(version: Option<&str>, schema: Option<&str>) -> Result<(), LoadError> {
    match version {
        Some("2.1.0") => Ok(()),
        Some(other) => Err(LoadError::UnsupportedVersion(other.to_string())),
        None => match schema {
            Some(s) if s.contains("sarif-2.1.0") || s.contains("sarif-schema-2.1.0") => Ok(()),
            _ => Err(LoadError::UnsupportedVersion("(none)".into())),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parse valid SARIF 2.1.0 logs via version or schema (including BOM, rtm schemas,
    /// and ignored unknown properties).
    #[test]
    fn parses_valid_210_logs_with_schema_bom_and_unknown_fields() {
        let log = parse_log(
            r#"{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"lint"}},"results":[]}]}"#,
        )
        .unwrap();
        assert_eq!(log.runs.len(), 1);
        assert_eq!(log.runs[0].tool.driver.name, "lint");

        let unknown = parse_log(
            r#"{"version":"2.1.0","x-custom":1,"runs":[{"tool":{"driver":{"name":"t","weird":[]}},"zzz":{}}]}"#,
        )
        .unwrap();
        assert_eq!(unknown.runs[0].tool.driver.name, "t");

        for (label, src) in [
            (
                "schema only",
                r#"{"$schema":"https://json.schemastore.org/sarif-2.1.0.json","runs":[]}"#,
            ),
            (
                "rtm schema only",
                r#"{"$schema":"https://schemastore.azurewebsites.net/schemas/json/sarif-2.1.0-rtm.5.json","runs":[]}"#,
            ),
            ("utf8 bom", "\u{feff}{\"version\":\"2.1.0\",\"runs\":[]}"),
        ] {
            let log = parse_log(src).unwrap_or_else(|e| panic!("{label}: {e}"));
            assert!(log.runs.is_empty(), "{label}");
        }
    }

    /// Detect rtm candidate numbers across schema URL forms and upgrade rtm.1-4 suppression
    /// `state` fields to `status` while leaving final/rtm.5 logs untouched.
    #[test]
    fn rtm_candidate_detection_and_suppression_state_upgrade() {
        for (url, expected) in [
            (
                "https://schemastore.azurewebsites.net/schemas/json/sarif-2.1.0-rtm.3.json",
                Some(3),
            ),
            ("http://json.schemastore.org/sarif-2.1.0-rtm.2", Some(2)),
            ("https://json.schemastore.org/sarif-2.1.0.json", None),
            ("http://x/sarif-2.1.0-rtm.2-other.json", None),
        ] {
            assert_eq!(rtm_candidate(url), expected, "{url}");
        }

        let status_for = |schema: &str| {
            let log = parse_log(&format!(
                r#"{{"version":"2.1.0","$schema":"{schema}","runs":[{{"tool":{{"driver":{{"name":"t"}}}},
                "results":[{{"message":{{"text":"m"}},"suppressions":[{{"kind":"inSource","state":"underReview"}}]}}]}}]}}"#
            ))
            .unwrap();
            log.runs[0].results.as_ref().unwrap()[0]
                .suppressions
                .as_ref()
                .unwrap()[0]
                .status
                .clone()
        };
        for (schema, expected) in [
            (
                "https://schemastore.azurewebsites.net/schemas/json/sarif-2.1.0-rtm.1.json",
                Some("underReview"),
            ),
            (
                "http://json.schemastore.org/sarif-2.1.0-rtm.4",
                Some("underReview"),
            ),
            // The final format has no `state`; it is not read as `status`.
            (
                "https://schemastore.azurewebsites.net/schemas/json/sarif-2.1.0-rtm.5.json",
                None,
            ),
        ] {
            assert_eq!(status_for(schema).as_deref(), expected, "{schema}");
        }
    }

    /// Refuse unsupported versions, missing version/schema, non-object JSON, and syntax errors
    /// with line numbers.
    #[test]
    fn rejects_invalid_json_non_sarif_and_unsupported_versions() {
        let older = parse_log(r#"{"version":"1.0.0","runs":[]}"#).unwrap_err();
        assert_eq!(older, LoadError::UnsupportedVersion("1.0.0".into()));
        assert!(older.to_string().contains("1.0.0"));

        let missing = parse_log(r#"{"runs":[]}"#).unwrap_err();
        assert_eq!(missing, LoadError::UnsupportedVersion("(none)".into()));

        let bad_json = parse_log("{\n  \"version\": \"2.1.0\",\n  oops\n}").unwrap_err();
        match bad_json {
            LoadError::Json { line, .. } => assert_eq!(line, 3),
            other => panic!("expected Json error, got {other:?}"),
        }

        let array = parse_log("[1,2]").unwrap_err();
        assert!(matches!(array, LoadError::NotSarif(_)), "{array:?}");
    }

    /// Treat explicit `null` SARIF fields (including `"runs": null`) as absent everywhere while
    /// preserving `null` values inside producer property bags.
    #[test]
    fn handles_null_fields_and_preserves_property_bag_nulls() {
        // `"runs": null` is legal-ish in the wild ("the tool failed to start").
        let null_runs = parse_log(r#"{"version":"2.1.0","runs":null}"#).unwrap();
        assert!(null_runs.runs.is_empty());

        let log = parse_log(
            r#"{"version":"2.1.0","properties":null,"runs":[{"tool":{"driver":{"name":"t","rules":null,"version":null}},
                "results":[{"ruleId":"R","message":{"text":"m","arguments":null},"properties":null,
                "relatedLocations":null,"locations":[{"physicalLocation":{"artifactLocation":{"uri":"a.js","uriBaseId":null}}}]}]}]}"#,
        )
        .unwrap();
        let r = &log.runs[0].results.as_ref().unwrap()[0];
        assert_eq!(r.rule_id.as_deref(), Some("R"));
        assert!(r.related_locations.is_empty());
        assert!(log.runs[0].tool.driver.rules.is_empty());

        // Property bags hold the producer's own data, where null is a value.
        let bag_log = parse_log(
            r#"{"version":"2.1.0","runs":[{"tool":{"driver":{"name":"t"}},
                "results":[{"message":{"text":"m"},"properties":{"note":null,"deep":{"x":null}}}]}]}"#,
        )
        .unwrap();
        let props = &bag_log.runs[0].results.as_ref().unwrap()[0].properties;
        assert_eq!(props.get("note"), Some(&serde_json::Value::Null));
        assert_eq!(props.get("deep"), Some(&serde_json::json!({"x": null})));
    }
}
