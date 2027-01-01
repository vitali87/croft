//! Resolve direct HTML dependencies from the approved source directory only.
//! No new listener, untrusted base URL or file: origin. Applications which
//! need a module server or a router can use PORTS instead.
use super::*;
use base64::Engine as _;
use html5gum::{DefaultEmitter, Token, Tokenizer};
use std::io::Read;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path};

pub(super) fn read(path: &Path, budget: usize) -> Result<Vec<u8>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(file.metadata()?.is_file(), "Expected a regular file");
    let mut data = Vec::new();
    file.take(budget as u64 + 1).read_to_end(&mut data)?;
    ensure!(data.len() <= budget, "Preview asset exceeds the size limit");
    Ok(data)
}

pub(super) fn read_text(path: &Path) -> Result<String> {
    Ok(String::from_utf8(read(path, MAX_SOURCE)?)?)
}

fn inline(root: &Path, tag: &[u8], src: &str, budget: &mut usize) -> Option<String> {
    let path = Path::new(src.split(['?', '#']).next()?);
    if !path.components().all(|p| {
        matches!(p, Component::CurDir)
            || matches!(p,Component::Normal(s) if !s.to_string_lossy().starts_with('.'))
    }) {
        return None;
    }
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let mime = match (tag, ext.as_str()) {
        (b"script", "js" | "mjs") => "text/javascript",
        (b"link", "css") => "text/css",
        (b"img", "jpg" | "jpeg") => "image/jpeg",
        (b"img", "png") => "image/png",
        (b"img", "gif") => "image/gif",
        (b"img", "webp") => "image/webp",
        (b"img", "svg") => "image/svg+xml",
        _ => return None,
    };
    let file = root.join(path).canonicalize().ok()?;
    if !file.starts_with(root) {
        return None;
    }
    let data = read(&file, *budget).ok()?;
    *budget -= data.len();
    Some(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(data)
    ))
}

pub(super) fn embed(path: &Path, source: &str) -> String {
    let Some(root) = path.parent().and_then(|dir| dir.canonicalize().ok()) else {
        return source.into();
    };
    let mut emitter = DefaultEmitter::<usize>::new_with_span();
    emitter.naively_switch_states(true);
    let mut out = String::new();
    let mut from = 0;
    let mut budget = MAX_SOURCE;
    let mut left = 128;
    for token in Tokenizer::new_with_emitter(source, emitter).flatten() {
        let Token::StartTag(tag) = token else {
            continue;
        };
        let key: &[u8] = match tag.name.as_slice() {
            b"img" | b"script" => b"src",
            b"link" => b"href",
            _ => continue,
        };
        let Some(value) = tag.attributes.get(key) else {
            continue;
        };
        if left == 0 || budget == 0 {
            break;
        }
        left -= 1;
        let Some(data) = inline(
            &root,
            &tag.name,
            &String::from_utf8_lossy(value),
            &mut budget,
        ) else {
            continue;
        };
        let (start, end) = (tag.span.start, tag.span.end);
        let Some(before) = source.get(from..start) else {
            continue;
        };
        let Some(raw) = source.get(start..end) else {
            continue;
        };
        if !raw.starts_with('<') || !raw.ends_with('>') {
            continue;
        }
        out.push_str(before);
        out.push('<');
        out.push_str(&String::from_utf8_lossy(&tag.name));
        for (name, value) in tag.attributes {
            if !name
                .iter()
                .all(|c| c.is_ascii_alphanumeric() || b"-_:.".contains(c))
            {
                continue;
            }
            out.push(' ');
            out.push_str(&String::from_utf8_lossy(&name));
            out.push_str("=\"");
            if name.as_slice() == key {
                out.push_str(&data)
            } else {
                out.push_str(&escape(&String::from_utf8_lossy(&value)))
            }
            out.push('"');
        }
        out.push('>');
        from = end;
    }
    out.push_str(&source[from..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_direct_in_tree_assets_without_reading_an_outside_file_or_a_symlink_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("site");
        std::fs::create_dir(&dir).unwrap();
        let page = dir.join("index.html");
        std::fs::write(dir.join("ui.js"), "hello").unwrap();
        std::fs::write(dir.join("ui.css"), "active").unwrap();
        std::fs::write(tmp.path().join("other.js"), "secret").unwrap();
        std::os::unix::fs::symlink(tmp.path(), dir.join("out")).unwrap();
        let html = embed(
            &page,
            r#"<p>☀</p><link href=ui.css rel="stylesheet"><script src="./ui.js?x" async></script><script src="../other.js"></script><script src="out/other.js"></script>"#,
        );
        assert!(html.contains("data:text/css;base64,YWN0aXZl"), "{html}");
        assert!(
            html.contains("data:text/javascript;base64,aGVsbG8=") && html.starts_with("<p>☀</p>")
        );
        assert_eq!(html.matches("other.js").count(), 2);
        assert!(!html.contains("c2VjcmV0"));
    }
}
