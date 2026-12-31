//! nbformat allows both one string and an array of fragments in a MIME bundle.
use super::*;
use std::fmt::Write as _;

#[derive(Clone)]
pub(super) enum Cell {
    Index(usize),
    Id(String),
    Legacy(Arc<str>),
}

fn content(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(lines) => lines.iter().filter_map(Value::as_str).collect(),
        _ => String::new(),
    }
}

impl Cell {
    fn locate<'a>(&mut self, cells: &'a [Value]) -> Result<&'a Value> {
        if let Self::Index(i) = *self {
            let cell = cells.get(i).context("Select a notebook cell first")?;
            ensure!(
                cell["cell_type"] == "code",
                "Select a code cell to see its outputs"
            );
            *self = if let Some(id) = cell["id"].as_str().filter(|s| !s.is_empty()) {
                Self::Id(id.to_owned())
            } else {
                Self::Legacy(content(&cell["source"]).into())
            };
        }
        let mut candidates = cells.iter().filter(|c| {
            c["cell_type"] == "code"
                && match self {
                    Self::Id(id) => c["id"].as_str() == Some(id.as_str()),
                    Self::Legacy(code) => {
                        c["id"].as_str().is_none_or(str::is_empty)
                            && content(&c["source"]) == code.as_ref()
                    }
                    Self::Index(_) => false,
                }
        });
        let selected = candidates
            .next()
            .context("Approved cell was removed or replaced")?;
        ensure!(
            candidates.next().is_none(),
            "Ambiguous cell identity. Use unique notebook cell IDs"
        );
        Ok(selected)
    }
}

type Chart<'a> = (
    &'static str,
    &'static [&'static str],
    &'a Value,
    &'static str,
);

fn chart(data: &Value) -> Option<Chart<'_>> {
    if let Some(options) = data.get("application/vnd.plotly.v1+json") {
        return Some((
            "Plotly",
            &["plotly.js-dist-min/plotly.min.js"],
            options,
            "Plotly.newPlot(el,spec.data,spec.layout,{...spec.config,responsive:true})",
        ));
    }
    if let Some(options) = data.get("application/vnd.echarts+json") {
        return Some((
            "ECharts",
            &["echarts/dist/echarts.min.js"],
            options,
            "const c=echarts.init(el);c.setOption(spec);addEventListener('resize',()=>c.resize())",
        ));
    }
    let (_, options) = data.as_object()?.iter().find(|(key, _)| {
        (key.starts_with("application/vnd.vega.v") || key.starts_with("application/vnd.vegalite.v"))
            && key.ends_with("+json")
    })?;
    Some((
        "Vega",
        &[
            "vega/build/vega.min.js",
            "vega-lite/build/vega-lite.min.js",
            "vega-embed/build/vega-embed.min.js",
        ],
        options,
        "vegaEmbed(el,spec,{actions:false})",
    ))
}

pub(super) fn output(text: &str, cell: &mut Cell) -> Result<Value> {
    let notebook: Value = serde_json::from_str(text).context("Invalid notebook JSON")?;
    let cell = cell.locate(
        notebook["cells"]
            .as_array()
            .context("Missing notebook cells")?,
    )?;
    let outputs = cell["outputs"]
        .as_array()
        .context("No output for this cell")?;
    // Only the option object goes to TGK. MIME data cannot choose a local
    // image path, stream file, or another view type through the outer spec.
    if let [one] = outputs.as_slice()
        && one["data"]["application/vnd.echarts+json"].is_object()
    {
        return Ok(json!({"chart":one["data"]["application/vnd.echarts+json"]}));
    }
    let mut html = String::from(
        r#"<!doctype html><meta charset="utf-8"><style>
body{font:15px system-ui;margin:1em}section{margin:0 0 1em}pre{white-space:pre-wrap;overflow-wrap:anywhere}
img,svg{max-width:100%;height:auto}table{border-collapse:collapse}th,td{padding:.35em .65em;border:1px solid #8888}
</style>"#,
    );
    if outputs.is_empty() {
        html.push_str("<p>Waiting for this cell to produce output…</p>");
    }
    let mut installed = std::collections::BTreeMap::new();
    for (i, out) in outputs.iter().enumerate() {
        write!(html, r#"<section id="output-{i}">"#)?;
        let data = &out["data"];
        if let Some((name, scripts, options, action)) = chart(data) {
            let loaded =
                installed
                    .entry(name)
                    .or_insert_with(|| match libraries::scripts(scripts) {
                        Ok(bundle) => {
                            html.push_str(&bundle);
                            true
                        }
                        Err(_) => false,
                    });
            if *loaded {
                let spec = script_value(options);
                write!(
                    html,
                    r#"<div aria-label="{name}" id="plot-{i}" style="width:100%;height:360px"></div>
<script>(()=>{{const el=document.getElementById('plot-{i}');const spec={spec};try{{{action}}}catch(e){{el.textContent=String(e)}}}})()</script>"#
                )?;
            } else if let Some(s) = data.get("text/html") {
                html.push_str(&content(s));
            } else {
                write!(
                    html,
                    "<p>Install the {name} preview libraries to enable this plot.</p><pre>{}</pre>",
                    escape(&content(&data["text/plain"]))
                )?;
            }
        } else if let Some(s) = data.get("text/html") {
            html.push_str(&content(s));
        } else if let Some(s) = data
            .get("application/javascript")
            .or_else(|| data.get("text/javascript"))
        {
            let code = script_value(&Value::String(content(s)));
            write!(
                html,
                r#"<script>new Function("element",{code})(document.getElementById("output-{i}"))</script>"#
            )?;
        } else if let Some(s) = data.get("image/svg+xml") {
            html.push_str(&content(s));
        } else if let Some(mime) = ["image/png", "image/jpeg", "image/gif", "image/webp"]
            .into_iter()
            .find(|k| data.get(k).is_some())
        {
            write!(
                html,
                r#"<img alt="Cell output" src="data:{mime};base64,{}">"#,
                escape(&content(&data[mime]))
            )?;
        } else {
            let plain = match out["output_type"].as_str() {
                Some("stream") => content(&out["text"]),
                Some("error") => format!(
                    "{} · {}\n{}",
                    content(&out["ename"]),
                    content(&out["evalue"]),
                    content(&out["traceback"])
                ),
                _ if data.get("text/plain").is_some() => content(&data["text/plain"]),
                _ => serde_json::to_string_pretty(data)?,
            };
            write!(html, "<pre>{}</pre>", escape(&plain))?;
        }
        html.push_str("</section>");
    }
    Ok(json!({"html":html}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixed_charts_get_containers_and_a_useful_fallback_without_local_bundles() {
        let book = json!({"cells":[{"cell_type":"code","source":"x","outputs":[
            {"data":{"application/vnd.plotly.v1+json":{"data":[{"y":[1,2]}]},"text/plain":"<plot>"}},
            {"data":{"application/vnd.vegalite.v5+json":{"mark":"line"}}},
            {"data":{"application/vnd.echarts+json":{"series":[]}}}
        ]}]});
        let spec = output(&book.to_string(), &mut Cell::Index(0)).unwrap();
        let page = spec["html"].as_str().unwrap();
        for engine in ["Plotly", "Vega", "ECharts"] {
            assert!(page.contains(engine), "missing {engine}");
        }
        assert!(!page.contains("<plot>"));
        assert!(!page.contains("https://cdn"));
    }

    #[test]
    fn a_legacy_notebook_can_move_but_not_replace_or_duplicate_an_approved_source() {
        let first = json!({"cell_type":"code","source":["foo","\n"],"outputs":[]});
        let other = json!({"cell_type":"code","source":"bar","outputs":[]});
        let book = |cells: Value| json!({"cells":cells}).to_string();
        let mut cell = Cell::Index(0);
        output(&book(json!([first, other])), &mut cell).unwrap();
        output(&book(json!([other, first])), &mut cell).unwrap();
        assert!(output(&book(json!([other, first, first])), &mut cell).is_err());
        assert!(output(&book(json!([other])), &mut cell).is_err());
    }
}
