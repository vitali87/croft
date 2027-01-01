//! The regular Markdown viewer stays passive. Only an explicit, trusted
//! interactive preview renders raw HTML, CSS and Mermaid.
use super::*;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd, html::push_html};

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

#[derive(Default)]
struct Targets {
    taken: std::collections::HashMap<String, usize>,
    has_base: bool,
}

impl Targets {
    fn reserve_html(&mut self, html: &str) {
        use html5gum::{DefaultEmitter, Token, Tokenizer};
        let mut emitter = DefaultEmitter::default();
        emitter.naively_switch_states(true);
        for token in Tokenizer::new_with_emitter(html, emitter).flatten() {
            let Token::StartTag(tag) = token else {
                continue;
            };
            let attr = |name: &[u8]| tag.attributes.get(name);
            if tag.name.as_slice() == b"base" && attr(b"href").is_some() {
                self.has_base = true;
            }
            if let Some(id) = attr(b"id") {
                self.taken
                    .insert(String::from_utf8_lossy(id).into_owned(), 0);
            }
            if tag.name.as_slice() == b"a"
                && let Some(name) = attr(b"name")
            {
                self.taken
                    .insert(String::from_utf8_lossy(name).into_owned(), 0);
            }
        }
    }

    // Keep the last suffix so repeated headings don't rescan every duplicate.
    // A literal "changes-1" also occupies a name.
    fn assign(&mut self, base: String) -> String {
        if base.is_empty() {
            return base;
        }
        let mut id = base.clone();
        while self.taken.contains_key(&id) {
            let n = self.taken.entry(base.clone()).or_default();
            *n += 1;
            id = format!("{base}-{n}");
        }
        self.taken.insert(id.clone(), 0);
        id
    }
}

// Keep the labels between passes so a later explicit target has priority.
// Let the HTML writer keep the original formatting and escape the attributes.
fn heading_ids(text: &str, options: Options) -> (bool, impl Iterator<Item = String>) {
    let mut targets = Targets::default();
    let mut label = None;
    let mut slugs = Vec::new();
    let mut html = String::new();
    for event in Parser::new_ext(text, options) {
        match event {
            Event::Start(Tag::Heading { id: Some(id), .. } | Tag::FootnoteDefinition(id)) => {
                targets.taken.insert(id.into_string(), 0);
            }
            Event::Html(raw) | Event::InlineHtml(raw) => html.push_str(&raw),
            Event::Start(Tag::Heading { id: None, .. }) => label = Some(String::new()),
            Event::Text(s) | Event::Code(s) => {
                if let Some(title) = &mut label {
                    title.push_str(&s);
                }
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(s) = label.take() {
                    slugs.push(crate::markdown::heading_slug(&s));
                }
            }
            _ => {}
        }
    }
    targets.reserve_html(&html);
    (
        targets.has_base,
        slugs.into_iter().map(move |base| targets.assign(base)),
    )
}

pub(super) fn page(path: &std::path::Path, text: &str, diagram: bool) -> Value {
    let mut body = String::new();
    let mut base = "";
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
        let (has_base, mut ids) = heading_ids(text, options);
        // Ladybird otherwise resolves #fragment links against about:blank.
        if !has_base {
            base = r#"<base href="about:srcdoc">"#;
        }
        let linked = Parser::new_ext(text, options).map(|mut event| {
            if let Event::Start(Tag::Heading { id, .. }) = &mut event
                && id.is_none()
            {
                *id = ids.next().filter(|s| !s.is_empty()).map(Into::into);
            }
            event
        });
        push_html(&mut body, linked);
        body = assets::embed(path, &body);
    }
    let mut page = format!("<!doctype html>{STYLE}{base}<main>{body}</main>");
    if body.contains("language-mermaid") {
        match libraries::scripts(libraries::MERMAID) {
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
