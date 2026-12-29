//! The program of extensions/languages (#3095), asked as croft asks it.

use croft_software_lang::ext_proto::{FileSource, serve};
use serde_json::{Value, json};

#[allow(dead_code)]
#[path = "../examples/syntax_colors.rs"]
mod syntax_colors;

fn ask(source: &mut impl FileSource, language: &str, text: &str) -> Value {
    ask_with(source, json!({ "language": language, "text": text }))
}

fn ask_with(source: &mut impl FileSource, params: Value) -> Value {
    request(source, "syntax/highlight", params)
}

fn request(source: &mut impl FileSource, method: &str, params: Value) -> Value {
    let request = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let mut said = Vec::new();
    serve(format!("{request}\n").as_bytes(), &mut said, source).unwrap();
    serde_json::from_slice(&said).unwrap()
}

/// The parts of `text` that have a name, as `name: part`.
fn parts(answer: &Value, text: &str) -> Vec<String> {
    let spans = answer["result"]["spans"].as_array().unwrap();
    let at = |span: &Value, i: usize| span[i].as_u64().unwrap() as usize;
    spans
        .iter()
        .map(|s| format!("{}: {}", s[2].as_str().unwrap(), &text[at(s, 0)..at(s, 1)]))
        .collect()
}

#[test]
fn every_language_of_the_manifest_is_colored() {
    let manifest = include_str!("../../../extensions/languages/extension.toml");
    let manifest: toml::Table = manifest.parse().unwrap();
    let listed = manifest["runtime"]["syntax"].as_array().unwrap();
    let declared = manifest["grammars"].as_array().unwrap();
    let ids: Vec<_> = declared.iter().map(|g| &g["id"]).collect();
    assert_eq!(listed.iter().collect::<Vec<_>>(), ids);

    let mut program = syntax_colors::Colors::default();
    for (language, text, part) in [
        (
            "arduino",
            "class Led {}; // é\nint x = 1;",
            "keyword: class",
        ),
        ("cuda", "return 1;", "keyword: return"),
        ("cake", "var s = \"é\";", "string: \"é\""),
        ("hiveql", "SELECT 1 -- all", "keyword: SELECT"),
    ] {
        assert!(ids.iter().any(|id| id.as_str() == Some(language)));
        let found = parts(&ask(&mut program, language, text), text);
        assert!(found.iter().any(|p| p == part), "{language}: {found:?}");
    }
    let why = &ask(&mut program, "gleam", "")["error"]["message"];
    assert_eq!(*why, "no grammar for gleam");
}

/// The answer after an edit builds on the one before, and is the same as one
/// from scratch.
#[test]
fn an_edit_is_colored_as_the_whole_text_is() {
    let mut program = syntax_colors::Colors::default();
    let mut text = String::from("int a = 1;\n/* b */ void f() { return; }\n");
    ask(&mut program, "arduino", &text);
    for (at, new) in [(4, "é_"), (0, "/* "), (0, "*/ "), (12, "\"")] {
        text.insert_str(at, new);
        let after_edit = ask(&mut program, "arduino", &text);
        let afresh = ask(&mut syntax_colors::Colors::default(), "arduino", &text);
        assert_eq!(after_edit, afresh, "{text}");
        // Another language's tree is no use here.
        ask(&mut program, "hiveql", "SELECT 1");
        ask(&mut program, "arduino", &text);
    }
}

/// Of what is not in view, the answer names the strings and comments only.
#[test]
fn a_part_of_a_text_is_colored() {
    let text = "/* a */ int b;\nint c; // d\nchar *e = \"f\";\n";
    let view = [text.find("int c").unwrap(), text.find("char").unwrap()];
    let params = json!({ "language": "arduino", "text": text, "within": view });
    let answer = ask_with(&mut syntax_colors::Colors::default(), params);
    let named = parts(&answer, text);
    let expected = [
        "string: /* a */",
        "type: int",
        "comment: // d",
        "string: \"f\"",
    ];
    let named: Vec<_> = (named.iter().map(String::as_str))
        .filter(|p| !p.starts_with("variable") && !p.starts_with("punctuation"))
        .collect();
    assert_eq!(named, expected);
}

#[test]
fn a_text_is_outlined_and_its_parts_are_known() {
    let text =
        "// é\nclass Led {\n  int pin;\n  void on() { go(pin); }\n};\nint *é() { return 0; }\n";
    let program = &mut syntax_colors::Colors::default();
    let params = json!({ "language": "arduino", "text": text });
    let answer = request(program, "syntax/outline", params);
    let part = |bytes: &Value| {
        let at = |i: usize| bytes[i].as_u64().unwrap() as usize;
        &text[at(0)..at(1)]
    };
    let symbols = answer["result"]["symbols"].as_array().unwrap().iter();
    let symbols: Vec<_> = symbols
        .map(|s| {
            assert_eq!(s["name"], part(&s["at"]));
            let first = part(&s["range"]).lines().next().unwrap();
            format!("{} {}: {first}", s["depth"], s["kind"].as_str().unwrap())
        })
        .collect();
    let expected = [
        "0 class: class Led {",
        "1 field: int pin;",
        "1 method: void on() { go(pin); }",
        "0 function: int *é() { return 0; }",
    ];
    assert_eq!(symbols, expected);

    let pin = text.find("pin)").unwrap();
    let selections = [[pin + 1, pin + 1], [0, text.len()]];
    let params = json!({ "language": "arduino", "text": text, "selections": selections });
    let answer = request(program, "syntax/selection_ranges", params);
    let ranges = &answer["result"]["ranges"];
    let around: Vec<_> = ranges[0].as_array().unwrap().iter().map(part).collect();
    assert_eq!(
        around[..6],
        [
            "pin",
            "(pin)",
            "go(pin)",
            "go(pin);",
            "{ go(pin); }",
            "void on() { go(pin); }"
        ]
    );
    assert_eq!(around.last(), Some(&text));
    assert_eq!(ranges[1], json!([]), "nothing is larger than all of it");
}
