//! Send typed JSON data to a fixed, offline viewer. No document string is
//! interpreted as markup, JavaScript, an ECharts option or a URL.
use super::{MAX_SOURCE, api, viewer_policy};
use anyhow::{Context, Result, ensure};
use serde::de::{Error as _, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value, json};
use std::collections::HashSet;

#[derive(Clone, Copy)]
pub(super) enum Format {
    Json,
    Comments,
    Lines,
}

const MAX_ITEMS: usize = 30_000;
const MAX_DEPTH: usize = 64;

// Store parent indices instead of repeating potentially long JSON pointers.
// Keep decimal lexemes intact, including IDs beyond JavaScript's safe range.
#[derive(Serialize)]
struct Item {
    parent: Option<usize>,
    key: String,
    kind: &'static str,
    text: String,
}

#[derive(Default)]
struct Tree(Vec<Item>);

impl Tree {
    fn parse(text: &str, format: Format) -> Result<Self> {
        let mut tree = Self::default();
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        if matches!(format, Format::Lines) {
            tree.0.push(Item {
                parent: None,
                key: String::new(),
                kind: "array",
                text: String::new(),
            });
            for (row, (line, value)) in text
                .lines()
                .enumerate()
                .filter(|(_, v)| !v.trim().is_empty())
                .enumerate()
            {
                let raw = serde_json::from_str(value)
                    .with_context(|| format!("Invalid JSON at line {}", line + 1))?;
                tree.add(Some(0), row.to_string(), raw, 1)?;
            }
        } else {
            let cleaned;
            let source = if matches!(format, Format::Comments) {
                cleaned = crate::jsonc::strip_jsonc(text);
                &cleaned
            } else {
                text
            };
            let raw = serde_json::from_str(source).map_err(|e| {
                anyhow::anyhow!("Invalid JSON at line {}, column {}", e.line(), e.column())
            })?;
            tree.add(None, String::new(), raw, 0)?;
        }
        Ok(tree)
    }

    fn add(
        &mut self,
        parent: Option<usize>,
        key: String,
        raw: &RawValue,
        depth: usize,
    ) -> Result<()> {
        ensure!(depth <= MAX_DEPTH, "JSON nesting exceeds 64 levels");
        ensure!(
            self.0.len() < MAX_ITEMS,
            "Explore up to 30,000 JSON values at once"
        );
        let value = raw.get();
        let (kind, text) = match value.as_bytes()[0] {
            b'{' => ("object", String::new()),
            b'[' => ("array", String::new()),
            b'"' => (
                "string",
                serde_json::from_str(value).context("Invalid JSON string")?,
            ),
            b'n' => ("null", value.to_owned()),
            b't' | b'f' => ("boolean", value.to_owned()),
            _ => ("number", value.to_owned()),
        };
        let idx = self.0.len();
        self.0.push(Item {
            parent,
            key,
            kind,
            text,
        });
        if matches!(kind, "object" | "array") {
            serde_json::Deserializer::from_str(value).deserialize_any(Children {
                tree: self,
                idx,
                depth,
            })?;
        }
        Ok(())
    }
}

// Walk members in source order, stopping at the budget even inside one very
// wide object. Duplicate names would make navigation by pointer ambiguous.
struct Children<'a> {
    tree: &'a mut Tree,
    idx: usize,
    depth: usize,
}

impl<'de> Visitor<'de> for Children<'_> {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON object or array")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut names = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !names.insert(key.clone()) {
                return Err(A::Error::custom("Duplicate JSON field name"));
            }
            self.tree
                .add(Some(self.idx), key, map.next_value()?, self.depth + 1)
                .map_err(A::Error::custom)?;
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let mut index = 0;
        while let Some(raw) = seq.next_element()? {
            self.tree
                .add(Some(self.idx), index.to_string(), raw, self.depth + 1)
                .map_err(A::Error::custom)?;
            index += 1;
        }
        Ok(())
    }
}

// Only a trusted .json file can select the existing API documentation view.
// In particular, a response containing an OpenAPI document stays inert.
#[derive(Deserialize)]
struct Version {
    openapi: Option<String>,
    swagger: Option<String>,
}

fn api_document(text: &str) -> bool {
    text.trim_start().starts_with('{')
        && serde_json::from_str::<Version>(text).is_ok_and(|v| {
            v.openapi.is_some_and(|s| s.starts_with("3.")) || v.swagger.as_deref() == Some("2.0")
        })
}

pub(super) fn page(text: &str, format: Format) -> Result<Value> {
    if matches!(format, Format::Json) && api_document(text) {
        return api::page(text);
    }
    let tree = Tree::parse(text, format)?;
    let data = serde_json::to_string(&tree.0)?.replace('<', r"\u003c");
    let style = include_str!("data.css");
    let controls = include_str!("data.js");
    let html = format!(
        include_str!("data.html"),
        policy = viewer_policy(style, controls),
        style = style,
        data = data,
        controls = controls
    );
    ensure!(html.len() <= MAX_SOURCE, "JSON preview exceeds 8 MiB");
    Ok(json!({"html":html}))
}
