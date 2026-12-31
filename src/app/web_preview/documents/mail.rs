//! Mail is never an active document. Rebuild a small set of formatting tags
//! and inline MIME images. No original tag, CSS rule or URL reaches the page.
use super::*;
use base64::Engine as _;
use html5gum::{DefaultEmitter, Token, Tokenizer};
use mail_parser::{MessageParser, MimeHeaders};
use std::collections::HashMap;
use std::fmt::Write as _;

const HEAD: &str = r#"<!doctype html><meta charset="utf-8">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; img-src data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<style>body{background:white;color:#222;margin:1.2em auto;max-width:45em;padding:0 1em;font:15px/1.45 system-ui;overflow-wrap:anywhere}
img{max-width:100%;height:auto}table{border-collapse:collapse}td,th{padding:.4em;border:1px solid #bbb}
header{border-bottom:1px solid #ddd;margin-bottom:1em;padding-bottom:1em}pre{white-space:pre-wrap}</style>"#;

pub(super) fn page(text: &str) -> Result<Value> {
    let mail = MessageParser::default()
        .parse(text.as_bytes())
        .context("Invalid email message")?;
    let body = mail.body_html(0).context("No readable message body")?;
    let mut images = HashMap::new();
    for part in mail.attachments() {
        let Some(id) = part.content_id() else {
            continue;
        };
        let mime = match image::guess_format(part.contents()) {
            Ok(image::ImageFormat::Png) => "image/png",
            Ok(image::ImageFormat::Jpeg) => "image/jpeg",
            Ok(image::ImageFormat::Gif) => "image/gif",
            Ok(image::ImageFormat::WebP) => "image/webp",
            _ => continue,
        };
        images.insert(
            id,
            format!(
                "data:{mime};base64,{}",
                base64::engine::general_purpose::STANDARD.encode(part.contents())
            ),
        );
    }
    let title = escape(mail.subject().unwrap_or("No subject"));
    let mut html = format!("{HEAD}<header><strong>{title}</strong></header>");
    filter(&mut html, &body, &images)?;
    Ok(json!({"html":html}))
}

fn allowed(tag: &str) -> bool {
    matches!(
        tag,
        "p" | "div"
            | "br"
            | "hr"
            | "span"
            | "img"
            | "b"
            | "i"
            | "u"
            | "s"
            | "strong"
            | "em"
            | "blockquote"
            | "center"
            | "sub"
            | "sup"
            | "small"
            | "code"
            | "pre"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ol"
            | "ul"
            | "li"
            | "table"
            | "thead"
            | "tbody"
            | "tfoot"
            | "tr"
            | "th"
            | "td"
            | "caption"
            | "figure"
            | "figcaption"
    )
}

fn style(source: &str) -> String {
    let mut safe = String::new();
    for declaration in source.split(';') {
        let Some((key, value)) = declaration.split_once(':') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        if matches!(
            key.as_str(),
            "color"
                | "background"
                | "background-color"
                | "border"
                | "border-radius"
                | "width"
                | "max-width"
                | "height"
                | "font"
                | "font-family"
                | "font-size"
                | "font-weight"
                | "font-style"
                | "line-height"
                | "margin"
                | "margin-bottom"
                | "margin-top"
                | "padding"
                | "text-align"
                | "vertical-align"
                | "text-decoration"
        ) && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b" .#%,'\"-".contains(&b))
        {
            let _ = write!(safe, "{key}:{value};");
        }
    }
    safe
}

fn filter(out: &mut String, body: &str, images: &HashMap<&str, String>) -> Result<()> {
    let mut emitter = DefaultEmitter::default();
    emitter.naively_switch_states(true);
    let mut skip = None;
    for token in Tokenizer::new_with_emitter(body, emitter).flatten() {
        if let Some(hidden) = &skip {
            if matches!(token,Token::EndTag(ref t) if &t.name==hidden) {
                skip = None;
            }
            continue;
        }
        match token {
            Token::String(s) => out.push_str(&escape(&String::from_utf8_lossy(&s))),
            Token::EndTag(t) => {
                let name = String::from_utf8_lossy(&t.name);
                if allowed(&name) {
                    write!(out, "</{name}>")?
                }
            }
            Token::StartTag(t) => {
                if matches!(
                    t.name.as_slice(),
                    b"script" | b"style" | b"iframe" | b"title" | b"object"
                ) {
                    skip = Some(t.name);
                    continue;
                }
                let name = String::from_utf8_lossy(&t.name);
                if !allowed(&name) {
                    continue;
                }
                write!(out, "<{name}")?;
                for (key, value) in t.attributes {
                    let key = String::from_utf8_lossy(&key);
                    let v = String::from_utf8_lossy(&value);
                    match key.as_ref() {
                        "src" if name == "img" => {
                            if let Some(data) =
                                v.strip_prefix("cid:").and_then(|cid| images.get(cid))
                            {
                                write!(out, " src=\"{data}\"")?;
                            }
                        }
                        "alt" | "title" | "align" | "bgcolor" | "colspan" | "rowspan" | "width"
                        | "height" => write!(out, " {key}=\"{}\"", escape(&v))?,
                        "style" => write!(out, " style=\"{}\"", escape(&style(&v)))?,
                        _ => {}
                    }
                }
                out.push('>');
            }
            _ => {}
        }
        ensure!(
            out.len() <= MAX_SOURCE * 2,
            "Message is too large to preview"
        );
    }
    Ok(())
}
