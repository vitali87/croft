//! Optional, local browser bundles. Paths are constants, independent of the
//! contents and location of a workspace. Never fetch a script to render a file.
use super::*;
use std::io::Read;

pub(super) const MERMAID: &[&str] = &["mermaid/dist/mermaid.min.js"];
pub(super) const PLOTLY: &[&str] = &["plotly.js-dist-min/plotly.min.js"];
pub(super) const ECHARTS: &[&str] = &["echarts/dist/echarts.min.js"];
pub(super) const VEGA: &[&str] = &[
    "vega/build/vega.min.js",
    "vega-lite/build/vega-lite.min.js",
    "vega-embed/build/vega-embed.min.js",
];
pub(super) const SWAGGER_CSS: &str = "swagger-ui-dist/swagger-ui.css";
pub(super) const SWAGGER_JS: &str = "swagger-ui-dist/swagger-ui-bundle.js";

fn root() -> PathBuf {
    std::env::var_os("CROFT_PREVIEW_LIBS")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::paths::config_dir().join("preview/node_modules"))
}

// Report file availability only. A setup check never executes optional code.
pub(in crate::app::web_preview) fn bundle_files() -> std::collections::BTreeMap<&'static str, bool>
{
    let root = root();
    [
        ("Mermaid", MERMAID),
        ("Plotly", PLOTLY),
        ("Notebook ECharts", ECHARTS),
        ("Vega-Lite", VEGA),
        ("Swagger UI", &[SWAGGER_CSS, SWAGGER_JS]),
    ]
    .map(|(name, files)| {
        let present = root.is_absolute()
            && files.iter().all(|file| {
                root.join(file)
                    .metadata()
                    .is_ok_and(|m| m.is_file() && (1..=MAX_SOURCE as u64).contains(&m.len()))
            });
        (name, present)
    })
    .into()
}

pub(super) fn asset(name: &'static str) -> Result<String> {
    let root = root();
    ensure!(
        root.is_absolute(),
        "CROFT_PREVIEW_LIBS must be an absolute path to node_modules"
    );
    let file = std::fs::File::open(root.join(name)).with_context(|| {
        format!("Install {name} in Croft's preview directory or set CROFT_PREVIEW_LIBS")
    })?;
    ensure!(
        file.metadata()?.is_file(),
        "Expected a regular file for {name}"
    );
    let mut text = String::new();
    file.take(MAX_SOURCE as u64 + 1).read_to_string(&mut text)?;
    ensure!(
        text.len() <= MAX_SOURCE,
        "{name} exceeds the 8 MiB library limit"
    );
    Ok(text)
}

pub(super) fn scripts(names: &[&'static str]) -> Result<String> {
    let mut page = String::new();
    for name in names {
        let js = asset(name)?;
        ensure!(
            !js.to_ascii_lowercase().contains("</script"),
            "Unsupported inline script in {name}"
        );
        page.push_str("<script>\n");
        page.push_str(&js);
        page.push_str("\n</script>\n");
    }
    Ok(page)
}
