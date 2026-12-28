//! Which modules reach each other in a circle (docs/EXTENSIONS.md, phase 1).
//! A module in a cycle cannot move to another crate, or be read on its own,
//! without the rest of it. [`KNOWN`] lists the cycles that are left. It may
//! only shrink: a new cycle, or a module that joins one, fails the test, and
//! so does a listed module that is out of its cycle, so whoever breaks one
//! also strikes it here.
//!
//! A module here is a file or directory directly under a crate's `src/`, and
//! it depends on another when its code outside tests names `crate::<other>`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::view_boundary::{rust_files, use_tree};

/// The crate roots and, for each, the module cycles that are left in it.
const KNOWN: &[(&str, &[&[&str]])] = &[
    ("crates/croft-software-core/src", &[]),
    ("crates/croft-software-formats/src", &[]),
    (
        "crates/croft-software-lang/src",
        &[&[
            "config_layers",
            "config_sync",
            "highlight",
            "import_vscode",
            "lsp",
            "prefs",
            "theme",
            "vscode_theme",
        ]],
    ),
    (
        "crates/croft-software-widgets/src",
        &[&["pane_host", "testing", "widgets"]],
    ),
    ("src", &[]),
];

type Graph = BTreeMap<String, BTreeSet<String>>;

/// The module of the crate at `src` that `file` belongs to: its first path
/// segment there. `None` for `lib.rs` and `main.rs`, which name every module.
fn module_of(src: &Path, file: &Path) -> Option<String> {
    let first = file.strip_prefix(src).ok()?.components().next()?;
    let name = first.as_os_str().to_str()?;
    let name = name.strip_suffix(".rs").unwrap_or(name);
    (name != "lib" && name != "main").then(|| name.to_string())
}

/// Rust source with its comments and the text of its string and character
/// literals blanked, so neither a doc link nor a fixture counts as code.
fn code_only(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < bytes.len() {
        let rest = &source[i..];
        let skipped = if rest.starts_with("//") {
            rest.find('\n').unwrap_or(rest.len())
        } else if rest.starts_with("/*") {
            block_comment_len(rest)
        } else if let Some(len) = raw_string_len(source, i) {
            len
        } else if rest.starts_with('"') {
            quoted_len(rest, '"')
        } else if rest.starts_with('\'') {
            char_literal_len(rest)
        } else {
            0
        };
        if skipped > 0 {
            out.push(' ');
            i += skipped;
        } else {
            let c = rest.chars().next().unwrap();
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

fn block_comment_len(s: &str) -> usize {
    let mut depth = 0;
    let mut i = 0;
    while i < s.len() {
        if s[i..].starts_with("/*") {
            depth += 1;
            i += 2;
        } else if s[i..].starts_with("*/") {
            depth -= 1;
            i += 2;
            if depth == 0 {
                return i;
            }
        } else {
            i += s[i..].chars().next().unwrap().len_utf8();
        }
    }
    s.len()
}

/// The length of the raw string that starts at `at` (`r"…"`, `br#"…"#`).
fn raw_string_len(source: &str, at: usize) -> Option<usize> {
    let named = source[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_');
    let rest = &source[at..];
    let body = rest.strip_prefix("br").or_else(|| rest.strip_prefix('r'))?;
    let hashes = body.len() - body.trim_start_matches('#').len();
    let text = body[hashes..].strip_prefix('"')?;
    if named {
        return None;
    }
    let close = format!("\"{}", "#".repeat(hashes));
    let end = text.find(&close).map_or(text.len(), |e| e + close.len());
    Some(rest.len() - text.len() + end)
}

fn quoted_len(s: &str, quote: char) -> usize {
    let mut escaped = false;
    for (i, c) in s.char_indices().skip(1) {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            c if c == quote => return i + c.len_utf8(),
            _ => {}
        }
    }
    s.len()
}

/// The length of the character literal at the start of `s`, or 0 when its
/// quote opens a lifetime.
fn char_literal_len(s: &str) -> usize {
    let mut chars = s.char_indices().skip(1);
    match (chars.next(), chars.next()) {
        (Some((_, '\\')), _) => quoted_len(s, '\''),
        (Some(_), Some((i, '\''))) => i + 1,
        _ => 0,
    }
}

/// `code` without its test-only items, and the names of the test-only
/// modules it keeps in files of their own (`#[cfg(test)] mod tests;`).
fn without_tests(code: &str) -> (String, Vec<String>) {
    let mut out = String::with_capacity(code.len());
    let mut modules = Vec::new();
    let mut rest = code;
    while let Some(at) = rest.find("#[cfg(") {
        let attr_len = rest[at..].find(']').map_or(rest.len() - at, |e| e + 1);
        let attr = &rest[at..at + attr_len];
        let test_only = attr.starts_with("#[cfg(test)")
            || attr.starts_with("#[cfg(all(test,")
            || attr.starts_with("#[cfg(any(test,");
        if !test_only {
            out.push_str(&rest[..at + attr_len]);
            rest = &rest[at + attr_len..];
            continue;
        }
        out.push_str(&rest[..at]);
        let item = &rest[at + attr_len..];
        let end = item_len(item);
        if let Some(name) = item[..end]
            .strip_suffix(';')
            .and_then(|i| i.split_once("mod "))
        {
            modules.push(name.1.trim().to_string());
        }
        rest = &item[end..];
    }
    out.push_str(rest);
    (out, modules)
}

/// How many bytes the item, field or statement at the start of `code` takes:
/// up to its `;`, its `,`, or the brace that closes its body.
fn item_len(code: &str) -> usize {
    let mut depth = 0i32;
    for (i, c) in code.char_indices() {
        match c {
            '{' | '(' | '[' => depth += 1,
            '}' | ')' | ']' if depth == 0 => return i,
            '}' | ')' | ']' => {
                depth -= 1;
                // `use a::{b, c};` goes on to its semicolon.
                if depth == 0 && c == '}' && !code[i + 1..].trim_start().starts_with(';') {
                    return i + 1;
                }
            }
            ';' | ',' if depth == 0 => return i + 1,
            _ => {}
        }
    }
    code.len()
}

/// Which modules of the crate at `src` each of its modules names outside
/// tests.
fn graph(src: &Path) -> Graph {
    let mut files = Vec::new();
    let mut test_files = BTreeSet::new();
    for file in rust_files(src) {
        let source = std::fs::read_to_string(&file).unwrap();
        let (code, tests) = without_tests(&code_only(&source));
        // `mod x;` in `a.rs` is `a/x.rs`; in a `mod.rs`, `lib.rs` or
        // `main.rs` it is beside the file.
        let stem = file.file_stem().unwrap().to_str().unwrap();
        let dir = match stem {
            "mod" | "lib" | "main" => file.parent().unwrap().to_path_buf(),
            _ => file.with_extension(""),
        };
        for name in tests {
            test_files.insert(dir.join(format!("{name}.rs")));
            test_files.insert(dir.join(name));
        }
        files.push((file, code));
    }
    files.retain(|(file, _)| !file.ancestors().any(|a| test_files.contains(a)));
    let modules: BTreeSet<String> = files
        .iter()
        .filter_map(|(file, _)| module_of(src, file))
        .collect();
    let mut graph: Graph = modules
        .iter()
        .map(|m| (m.clone(), BTreeSet::new()))
        .collect();
    for (file, code) in &files {
        let Some(from) = module_of(src, file) else {
            continue;
        };
        for (at, _) in code.match_indices("crate::") {
            if code[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
                continue;
            }
            for path in use_tree(&code[at + "crate::".len()..]).0 {
                let to = path.split("::").next().unwrap();
                if to != from && modules.contains(to) {
                    graph.get_mut(&from).unwrap().insert(to.to_string());
                }
            }
        }
    }
    graph
}

/// The groups of modules that each reach one another, sorted.
fn cycles(graph: &Graph) -> Vec<Vec<String>> {
    let reach: BTreeMap<&str, BTreeSet<&str>> = graph
        .keys()
        .map(|from| {
            let mut seen = BTreeSet::new();
            let mut next = vec![from.as_str()];
            while let Some(m) = next.pop() {
                next.extend(
                    graph[m]
                        .iter()
                        .map(String::as_str)
                        .filter(|to| seen.insert(*to)),
                );
            }
            (from.as_str(), seen)
        })
        .collect();
    let mut groups = BTreeSet::new();
    for (from, to) in &reach {
        let group: Vec<String> = to
            .iter()
            .filter(|m| reach[*m].contains(from))
            .map(|m| (*m).to_string())
            .collect();
        if !group.is_empty() {
            groups.insert(group);
        }
    }
    groups.into_iter().collect()
}

#[test]
fn the_only_module_cycles_are_the_known_ones() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let packaged = root.join("Cargo.toml.orig").is_file();
    for (src, known) in KNOWN {
        if packaged && src.starts_with("crates/") {
            continue;
        }
        let graph = graph(&root.join(src));
        assert!(graph.len() > 1, "{src} has modules");
        let found = cycles(&graph);
        let edges: Vec<String> = found
            .iter()
            .flat_map(|group| {
                group.iter().map(|from| {
                    let to: Vec<_> = graph[from].iter().filter(|t| group.contains(t)).collect();
                    format!("{from} -> {to:?}")
                })
            })
            .collect();
        assert_eq!(
            found,
            *known,
            "the module cycles in {src} (left) are not the listed ones (right). Move what \
             both sides need to a module of its own rather than add to KNOWN; strike from \
             KNOWN what is out of its cycle. Who names whom now:\n{}",
            edges.join("\n")
        );
    }
}

#[test]
fn a_cycle_is_found_in_code_and_not_in_tests_comments_or_strings() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| {
        let path = dir.path().join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write("lib.rs", "mod a; mod b; mod c; mod d;\nuse crate::a::A;\n");
    // a and b reach each other, b from a file of its own directory.
    write("a.rs", "use crate::{\n    b::{self, B},\n};\n");
    write("b.rs", "mod inner;\n");
    write(
        "b/inner.rs",
        "fn f<'a>(q: char) { q == '\"'; crate::a::go(); }\n",
    );
    // c names a, and is named back only where it does not count.
    write("c.rs", "fn f() { crate::a::go() }\n");
    write(
        "d.rs",
        "/// See [`crate::c`].\n/* crate::c /* crate::c */ crate::c */\n\
         const S: &str = \"crate::c \\\" crate::c\";\nconst R: &str = r#\"\"crate::c\"#;\n\
         #[cfg(test)]\nuse crate::{c, a};\n#[cfg(test)]\nmod tests;\n\
         #[cfg(any(test, feature = \"test-hooks\"))]\nfn t() { crate::c::go() }\n\
         fn mycrate() { mycrate::c::go() }\n",
    );
    write("d/tests.rs", "use crate::c::C;\n");
    write("c/more.rs", "use crate::d::D;\n");
    let graph = graph(dir.path());
    let names = |m: &str| graph[m].iter().map(String::as_str).collect::<Vec<_>>();
    assert_eq!(names("a"), ["b"]);
    assert_eq!(names("b"), ["a"]);
    assert_eq!(names("c"), ["a", "d"]);
    assert_eq!(names("d"), [""; 0]);
    assert_eq!(cycles(&graph), [["a", "b"]]);
}
