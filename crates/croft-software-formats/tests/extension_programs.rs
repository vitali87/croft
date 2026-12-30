//! The programs of the extensions in extensions/ (#3095), asked as croft asks
//! them.

use std::io::Write as _;
use std::path::Path;

use croft_software_formats::ext_proto::{FileSource, serve};
use serde_json::{Value, json};

#[allow(dead_code)]
#[path = "../examples/archive_tree.rs"]
mod archive_tree;

/// The program's answer to one request.
fn ask(source: &mut impl FileSource, method: &str, params: Value) -> Value {
    let request = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let mut said = Vec::new();
    serve(format!("{request}\n").as_bytes(), &mut said, source).unwrap();
    serde_json::from_slice(&said).unwrap()
}

fn zip_file(path: &Path, members: &[(&str, &str)]) {
    let mut zip = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, text) in members {
        let options = zip::write::SimpleFileOptions::default();
        zip.start_file(*name, options).unwrap();
        zip.write_all(text.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn an_archive_is_a_tree_its_files_come_out_of() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("comic.cbz");
    zip_file(&path, &[("pages/1.txt", "one"), ("info.txt", "a comic")]);
    let program = &mut archive_tree::Archive;
    let got = ask(program, "trees/open", json!({ "path": path }));
    let nodes = got["result"]["nodes"].as_array().unwrap();
    let ids: Vec<_> = nodes.iter().map(|node| &node["id"]).collect();
    assert_eq!(ids, ["pages/", "pages/1.txt", "info.txt"]);

    let to = tmp.path().join("out");
    let params = json!({ "path": path, "node": "pages/1.txt", "to": to });
    assert_eq!(ask(program, "trees/save", params)["result"], json!({}));
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "one");

    // A virtual machine's archive is a tar.
    let machine = tmp.path().join("machine.ova");
    let mut tar = tar::Builder::new(std::fs::File::create(&machine).unwrap());
    let mut header = tar::Header::new_gnu();
    header.set_size(2);
    header.set_mode(0o600);
    header.set_cksum();
    let member = &b"vm"[..];
    tar.append_data(&mut header, "machine.ovf", member).unwrap();
    tar.finish().unwrap();
    let got = ask(program, "trees/open", json!({ "path": machine }));
    assert_eq!(got["result"]["nodes"][0]["id"], "machine.ovf");
}
