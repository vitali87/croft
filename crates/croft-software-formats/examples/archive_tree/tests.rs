//! Asking the program as croft asks it, and its reader (#179).

use std::io::Write as _;
use std::path::Path;

use croft_software_formats::archive::ArchiveKind;
use croft_software_formats::ext_proto::{FileSource, serve};
use serde_json::{Value, json};

use super::Archive;
use super::archive::{TAR_LIST_CAP, ZIP_LIST_CAP, extract, kind, list, tar_stream};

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

fn write_zip_with_entries(path: &Path, n: usize) {
    let f = std::fs::File::create(path).unwrap();
    let mut z = zip::ZipWriter::new(f);
    let o =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for i in 0..n {
        z.start_file(i.to_string(), o).unwrap();
    }
    z.finish().unwrap();
}

/// #1645: the issue's tar of `proj/`, `proj/README.md` and `proj/main.rs`.
fn proj_tar() -> Vec<u8> {
    let mut t = tar::Builder::new(Vec::new());
    let mut dir = tar::Header::new_ustar();
    dir.set_entry_type(tar::EntryType::Directory);
    dir.set_size(0);
    dir.set_mode(0o700);
    dir.set_cksum();
    t.append_data(&mut dir, "proj/", std::io::empty()).unwrap();
    for (name, body) in [
        ("proj/README.md", "hello\n"),
        ("proj/main.rs", "fn main(){}\n"),
    ] {
        let mut hdr = tar::Header::new_ustar();
        hdr.set_size(body.len() as u64);
        hdr.set_mode(0o600);
        hdr.set_cksum();
        t.append_data(&mut hdr, name, body.as_bytes()).unwrap();
    }
    t.into_inner().unwrap()
}

/// `bytes` compressed as a `kind` stream, by the crates the reader
/// decodes with.
fn compressed(kind: ArchiveKind, bytes: &[u8]) -> Vec<u8> {
    match kind {
        ArchiveKind::TarXz => {
            let mut xz = Vec::new();
            lzma_rs::xz_compress(&mut std::io::Cursor::new(bytes), &mut xz).unwrap();
            xz
        }
        ArchiveKind::TarBz2 => {
            let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::fast());
            bz.write_all(bytes).unwrap();
            bz.finish().unwrap()
        }
        ArchiveKind::TarZst => {
            ruzstd::encoding::compress_to_vec(bytes, ruzstd::encoding::CompressionLevel::Fastest)
        }
        _ => unreachable!("{kind:?}"),
    }
}

#[test]
fn an_archive_is_a_tree_its_files_come_out_of() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("comic.cbz");
    zip_file(&path, &[("pages/1.txt", "one"), ("info.txt", "a comic")]);
    let program = &mut Archive;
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

/// The members of the archive at `path`, of the kind that it is found to be.
fn members(path: &Path) -> (ArchiveKind, Vec<String>) {
    let kind = kind(path).unwrap();
    let entries = list(path, kind).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    (kind, entries.into_iter().map(|e| e.path).collect())
}

/// A name neither the file's own bytes nor the zip crate say right (#1224) is
/// listed as other tools show it, and its file comes out by that name.
#[test]
fn a_member_named_without_the_utf8_flag_is_listed_and_extracted() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("w.zip");
    let name = "src/ünï cödé/файл.txt";
    zip_file(&path, &[(name, "x")]);
    // General-purpose flag bit 11 cleared, as Info-ZIP `zip` 3.0 leaves it.
    let mut bytes = std::fs::read(&path).unwrap();
    for i in 0..bytes.len() - 10 {
        match &bytes[i..i + 4] {
            b"PK\x03\x04" => bytes[i + 7] &= !0x08,
            b"PK\x01\x02" => bytes[i + 9] &= !0x08,
            _ => {}
        }
    }
    std::fs::write(&path, bytes).unwrap();
    assert_eq!(members(&path).1, [name]);
    let to = tmp.path().join("out");
    extract(&path, ArchiveKind::Zip, name, &to).unwrap();
    assert_eq!(std::fs::read_to_string(&to).unwrap(), "x");
    let missing = extract(&path, ArchiveKind::Zip, "nothing", &to).unwrap_err();
    assert_eq!(missing.to_string(), "no such member: nothing");
}

/// #1645: `.tar.xz`, `.tar.bz2`, and `.tar.zst` list their three members
/// under every extension alias and with none, and give them out. So does a
/// `.tar.gz`.
#[test]
fn compressed_tars_list_and_extract_by_name_and_content() {
    let tmp = tempfile::tempdir().unwrap();
    let tar = proj_tar();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&tar).unwrap();
    let gz = gz.finish().unwrap();
    for (want, names) in [
        (ArchiveKind::TarGz, ["a.tar.gz", "a.tgz", "gz-asset"]),
        (ArchiveKind::TarXz, ["a.tar.xz", "a.txz", "xz-asset"]),
        (ArchiveKind::TarBz2, ["a.tar.bz2", "a.tbz", "bz2-asset"]),
        (ArchiveKind::TarZst, ["a.tar.zst", "a.tzst", "zst-asset"]),
    ] {
        let payload = match want {
            ArchiveKind::TarGz => gz.clone(),
            _ => compressed(want, &tar),
        };
        for name in names {
            let path = tmp.path().join(name);
            std::fs::write(&path, &payload).unwrap();
            let all = ["proj/", "proj/README.md", "proj/main.rs"];
            assert_eq!(
                members(&path),
                (want, all.map(String::from).into()),
                "{name}"
            );
            let to = tmp.path().join("out");
            extract(&path, want, "proj/main.rs", &to).unwrap();
            assert_eq!(std::fs::read_to_string(&to).unwrap(), "fn main(){}\n");
        }
    }
}

/// #1645: a V7 tar (no `ustar` magic, `tar --format=v7`) and an empty
/// tar (zero blocks) inside xz both list; a file that is no tar does not.
#[test]
fn a_v7_or_empty_tar_xz_lists() {
    let tmp = tempfile::tempdir().unwrap();
    let mut t = tar::Builder::new(Vec::new());
    let body = "old\n";
    let mut hdr = tar::Header::new_old();
    hdr.set_size(body.len() as u64);
    hdr.set_mode(0o600);
    hdr.set_cksum();
    t.append_data(&mut hdr, "v7.txt", body.as_bytes()).unwrap();
    let v7 = t.into_inner().unwrap();
    assert_ne!(&v7[257..262], b"ustar");
    for (tar_bytes, want) in [(v7, &["v7.txt"][..]), (Vec::new(), &[][..])] {
        let path = tmp.path().join("a.tar.xz");
        std::fs::write(&path, compressed(ArchiveKind::TarXz, &tar_bytes)).unwrap();
        assert_eq!(members(&path).1, want);
    }
    for kind in [ArchiveKind::TarXz, ArchiveKind::TarBz2, ArchiveKind::TarZst] {
        let path = tmp.path().join("notes");
        std::fs::write(&path, compressed(kind, b"just some notes\n")).unwrap();
        assert!(list(&path, kind).is_err(), "{kind:?}");
    }
}

/// #1645: a `.tar.bz2` of several streams (`pbzip2`, `lbzip2`) and a
/// `.tar.zst` of several frames, each behind a skippable frame (`pzstd`),
/// list every member, as `tar` does, not only the first stream's.
#[test]
fn a_multi_stream_tar_bz2_or_tar_zst_lists_every_member() {
    let tmp = tempfile::tempdir().unwrap();
    let tar = proj_tar();
    // Mid-way through the second member's header.
    let (head, tail) = tar.split_at(700);
    for want in [ArchiveKind::TarBz2, ArchiveKind::TarZst] {
        let mut bytes = Vec::new();
        for part in [head, tail] {
            if want == ArchiveKind::TarZst {
                bytes.extend_from_slice(&0x184D_2A50u32.to_le_bytes());
                bytes.extend_from_slice(&4u32.to_le_bytes());
                bytes.extend_from_slice(b"skip");
            }
            bytes.extend(compressed(want, part));
        }
        // By content: `pzstd` output opens with a skippable frame, not the
        // zstd magic.
        let path = tmp.path().join("asset");
        std::fs::write(&path, &bytes).unwrap();
        let (kind, all) = members(&path);
        assert_eq!((kind, all.len()), (want, 3));
    }
}

/// #493: a zip is refused for the length of its list of files, before that is
/// read, not for its size.
#[test]
fn a_zip_with_too_many_files_is_refused_and_a_large_one_is_not() {
    let tmp = tempfile::tempdir().unwrap();
    let many = tmp.path().join("many.zip");
    // At least 47 bytes of the list each.
    write_zip_with_entries(&many, (ZIP_LIST_CAP / 47) as usize);
    let err = list(&many, ArchiveKind::Zip).unwrap_err().to_string();
    assert!(err.contains("too many files in it to list"), "{err}");

    let large = tmp.path().join("large.zip");
    let body = "x".repeat(ZIP_LIST_CAP as usize + 1);
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&large).unwrap());
    let stored =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    zip.start_file("data.txt", stored).unwrap();
    zip.write_all(body.as_bytes()).unwrap();
    zip.finish().unwrap();
    assert_eq!(list(&large, ArchiveKind::Zip).unwrap().len(), 1);

    let ordinary = tmp.path().join("ordinary.jar");
    write_zip_with_entries(&ordinary, 38_000);
    assert_eq!(list(&ordinary, ArchiveKind::Zip).unwrap().len(), 38_000);

    // Past 65535 members the length is in the ZIP64 record.
    let zip64 = tmp.path().join("zip64.zip");
    write_zip_with_entries(&zip64, 70_000);
    assert_eq!(list(&zip64, ArchiveKind::Zip).unwrap().len(), 70_000);
    let moved = tmp.path().join("moved.zip");
    let bytes = [&b"#!/bin/sh\n"[..], &std::fs::read(&zip64).unwrap()].concat();
    std::fs::write(&moved, bytes).unwrap();
    assert_eq!(list(&moved, ArchiveKind::Zip).unwrap().len(), 70_000);
}

/// #198: so is a tar, for its size, as all of it is read to list it.
#[test]
fn a_tar_past_the_cap_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let big = tmp.path().join("big.tar");
    let file = std::fs::File::create(&big).unwrap();
    file.set_len(TAR_LIST_CAP + 1).unwrap();
    let err = list(&big, ArchiveKind::Tar).unwrap_err().to_string();
    assert!(err.contains("too large to list"), "{err}");
}

/// #1645 negative: `.tar.xz`, `.tar.bz2`, and `.tar.zst` decoding past the
/// cap are refused, and list fine under it.
#[test]
fn compressed_tars_past_decoded_cap_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let tar = proj_tar();
    for kind in [ArchiveKind::TarXz, ArchiveKind::TarBz2, ArchiveKind::TarZst] {
        let p = tmp.path().join(format!("{kind:?}"));
        std::fs::write(&p, compressed(kind, &tar)).unwrap();
        let walk = |cap| -> std::io::Result<usize> {
            let mut a = tar::Archive::new(tar_stream(&p, kind, cap)?);
            a.entries()?.try_fold(0, |n, e| e.map(|_| n + 1))
        };
        let err = walk(1024).unwrap_err();
        let said = err.to_string();
        assert!(said.contains("past the listing cap"), "{kind:?}: {said}");
        assert_eq!(walk(TAR_LIST_CAP).unwrap(), 3, "{kind:?}");
    }
}
