//! An extension program (#3095) that shows a zip or tar archive as a tree, with
//! croft's own archive reader: the program of extensions/archives.

use std::collections::BTreeMap;
use std::path::Path;

use croft_software_formats::archive::{self, ArchiveKind};
use croft_software_formats::ext_proto::{FileSource, Node, Tree, serve};

pub struct Archive;

/// What is in one folder: the folders by name, and the files with their sizes.
#[derive(Default)]
struct Folder {
    folders: BTreeMap<String, Folder>,
    files: BTreeMap<String, u64>,
}

impl Folder {
    fn at(&mut self, path: &str) -> &mut Folder {
        let parts = path.split('/').filter(|part| !part.is_empty());
        parts.fold(self, |folder, part| {
            folder.folders.entry(part.to_string()).or_default()
        })
    }

    /// Its nodes, folders first. A node's id is its path in the archive.
    fn nodes(self, under: &str, depth: usize, nodes: &mut Vec<Node>) {
        for (label, folder) in self.folders {
            let id = format!("{under}{label}/");
            nodes.push(Node {
                id: id.clone(),
                label,
                depth,
                ..Node::default()
            });
            folder.nodes(&id, depth + 1, nodes);
        }
        for (label, size) in self.files {
            nodes.push(Node {
                id: format!("{under}{label}"),
                label,
                detail: Some(format!("{size} bytes")),
                depth,
                file: true,
            });
        }
    }
}

/// An extension's manifest gives this program files of any name. All but one of
/// those are zip files; a virtual machine's `.ova` is a tar.
fn kind(path: &Path) -> ArchiveKind {
    let ova = path
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("ova"));
    match archive::kind_from_ext(path) {
        Some(kind) => kind,
        None if ova => ArchiveKind::Tar,
        None => ArchiveKind::Zip,
    }
}

impl FileSource for Archive {
    fn tree(&mut self, path: &Path) -> Result<Tree, String> {
        let view = archive::list(path, kind(path)).map_err(|e| e.to_string())?;
        let mut top = Folder::default();
        for entry in view.entries {
            if entry.dir {
                top.at(&entry.path);
                continue;
            }
            let (folder, name) = entry.path.rsplit_once('/').unwrap_or(("", &entry.path));
            top.at(folder).files.insert(name.to_string(), entry.size);
        }
        let mut nodes = Vec::new();
        top.nodes("", 0, &mut nodes);
        Ok(Tree { nodes })
    }

    fn save_node(&mut self, path: &Path, node: &str, to: &Path) -> Result<(), String> {
        let folder = to.with_extension("d");
        let saved = archive::extract_member(path, kind(path), node, &folder)
            .and_then(|file| std::fs::rename(file, to));
        let _ = std::fs::remove_dir_all(&folder);
        saved.map_err(|e| e.to_string())
    }
}

fn main() -> std::io::Result<()> {
    serve(std::io::stdin().lock(), std::io::stdout(), &mut Archive)
}
