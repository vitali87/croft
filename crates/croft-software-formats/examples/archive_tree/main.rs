//! An extension program (#3095) that shows a zip or tar archive as a tree: the
//! program of extensions/archives.

mod archive;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::Path;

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

impl FileSource for Archive {
    fn tree(&mut self, path: &Path) -> Result<Tree, String> {
        let kind = archive::kind(path).map_err(|e| e.to_string())?;
        let entries = archive::list(path, kind).map_err(|e| format!("Archive open failed: {e}"))?;
        let mut top = Folder::default();
        for entry in entries {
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
        archive::kind(path)
            .and_then(|kind| archive::extract(path, kind, node, to))
            .map_err(|e| e.to_string())
    }
}

fn main() -> std::io::Result<()> {
    serve(std::io::stdin().lock(), std::io::stdout(), &mut Archive)
}
