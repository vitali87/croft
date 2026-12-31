//! The regular Markdown viewer stays passive. Only an explicit, trusted
//! interactive preview renders raw HTML, CSS and Mermaid.
use super::*;
use pulldown_cmark::{Options, Parser, html::push_html};

const STYLE: &str = r#"<meta charset="utf-8"><style>
html{background:#fff;color:#212a38}body{font:16px/1.55 system-ui,sans-serif;margin:auto;max-width:58em;padding:1.4em;overflow-wrap:anywhere}
a{color:#1661bf}img{max-width:100%}h1,h2{line-height:1.25;border-bottom:1px solid #c8cfdb;padding-bottom:.25em}
h1:first-child{margin-top:.2em}pre,code{background:#eef2f7;border-radius:.3em}pre{padding:1em;overflow:auto}
code{font-size:.88em}blockquote{border-left:.25em solid #c7d5ea;padding-left:1em;margin-left:0;color:#455773}
table{border-collapse:collapse}th,td{border:1px solid #ccd4df;padding:.3em .8em}th{background:#f4f7fb}
.croft-diagram{margin:1.1em 0;border:1px solid #c4cddd;border-radius:8px;overflow:hidden;background:white}
.croft-diagram>div:first-child{display:flex;gap:6px;padding:7px;background:#f4f7fb}
.croft-diagram button{border:1px solid #c4cddd;padding:.3em .7em;background:white;color:#233951;border-radius:5px;cursor:pointer}
.croft-diagram button:hover{background:#deecff}.croft-viewport{cursor:grab;overflow:auto;max-height:72vh;touch-action:none;user-select:none}
.croft-viewport:active{cursor:grabbing}.croft-viewport svg{display:block;margin:auto}
</style>"#;

pub(super) fn page(path: &std::path::Path, text: &str, diagram: bool) -> Value {
    let mut body = String::new();
    if diagram {
        body = format!(
            "<pre><code class=\"language-mermaid\">{}</code></pre>",
            escape(text)
        );
    } else {
        let options = Options::ENABLE_TABLES
            | Options::ENABLE_FOOTNOTES
            | Options::ENABLE_STRIKETHROUGH
            | Options::ENABLE_TASKLISTS
            | Options::ENABLE_GFM
            | Options::ENABLE_HEADING_ATTRIBUTES;
        push_html(&mut body, Parser::new_ext(text, options));
        body = assets::embed(path, &body);
    }
    let mut page = format!("<!doctype html>{STYLE}<main>{body}</main>");
    if body.contains("language-mermaid") {
        match libraries::scripts(&["mermaid/dist/mermaid.min.js"]) {
            Ok(scripts) => {
                page.push_str(&scripts);
                page.push_str("<script>");
                page.push_str(include_str!("diagrams.js"));
                page.push_str("</script>");
            }
            Err(e) => page.push_str(&format!("<p>Mermaid · {}</p>", escape(&e.to_string()))),
        }
    }
    json!({"html":page})
}
