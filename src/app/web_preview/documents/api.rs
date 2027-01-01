//! Swagger UI reads the approved buffer. Keep the spec out of query strings
//! and disable online validation even when a network connection is available.
use super::*;
use std::fmt::Write as _;

pub(super) fn page(text: &str) -> Result<Value> {
    let spec: Value = if text.trim_start().starts_with('{') {
        serde_json::from_str(text).context("Invalid JSON document")?
    } else {
        serde_yaml_ng::from_str(text).context("Invalid YAML document")?
    };
    ensure!(
        spec["openapi"]
            .as_str()
            .is_some_and(|v| v.starts_with("3."))
            || spec["swagger"] == "2.0",
        "Expected an OpenAPI 3 or Swagger 2 document"
    );
    // A srcdoc page has an opaque base. Swagger resolves every local
    // schema reference against it, even if the spec has no remote refs.
    let mut page = String::from(
        r#"<!doctype html><meta charset="utf-8"><base href="https://croft.invalid/"><style>
body{font:15px/1.5 system-ui;color:#273750;background:white;margin:0}
#summary{padding:1em}code{color:#0d618b;overflow-wrap:anywhere}summary{cursor:pointer}
</style><main id="api"></main><div id="summary">"#,
    );
    let title = spec["info"]["title"]
        .as_str()
        .unwrap_or("API documentation");
    write!(page, "<h1>{}</h1>", escape(title))?;
    if let Some(paths) = spec["paths"].as_object() {
        for (path, item) in paths {
            for method in [
                "get", "put", "post", "delete", "options", "head", "patch", "trace",
            ] {
                if let Some(op) = item.get(method) {
                    let label = op["summary"]
                        .as_str()
                        .or_else(|| op["operationId"].as_str())
                        .unwrap_or("");
                    let description = op["description"].as_str().unwrap_or("");
                    write!(
                        page,
                        "<details><summary><code>{} {}</code> {}</summary>{}</details>",
                        method.to_ascii_uppercase(),
                        escape(path),
                        escape(label),
                        escape(description)
                    )?;
                }
            }
        }
    }
    match (libraries::asset("swagger-ui-dist/swagger-ui.css"),libraries::scripts(&["swagger-ui-dist/swagger-ui-bundle.js"])) {
        (Ok(css),Ok(js))=>{
            let spec=script_value(&Value::String(spec.to_string()));
            write!(page,r##"</div><style>{css}</style>{js}
<script>
SwaggerUIBundle({{
  dom_id:"#api", spec:JSON.parse({spec}), validatorUrl:null,
  queryConfigEnabled:false, persistAuthorization:false, withCredentials:false,
  filter:true, displayRequestDuration:true, docExpansion:"list",
  onComplete:()=>document.getElementById("summary").hidden=true
}});
</script>"##)?;
        }
        _=>page.push_str("<p>Install swagger-ui-dist in Croft's preview directory for schemas and Try it out.</p></div>"),
    }
    Ok(json!({"html":page}))
}
