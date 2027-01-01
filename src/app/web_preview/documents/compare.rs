//! Compare a Git image without staging it, checking out either version or
//! passing a workspace path to the renderer. F5 rereads the same pair.
mod pixels;

use super::{
    App, Binding, Document, MAX_SOURCE, Pane, Render, SidebarView, Source, assets, filename,
};
use crate::git::{BlobRevision, ChangeSection, read_preview_blob};
use crate::jobs::{Job, Poll, Start};
use crate::widgets::source_control::KeyStop;
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

#[derive(Clone, Copy)]
enum Pair {
    Editor,
    Staged,
    Unstaged,
}

#[derive(Clone)]
pub(super) struct Target {
    root: PathBuf,
    name: String,
    pair: Pair,
}

const CHOOSE_IMAGE: &str = "Open an image or select one in Source Control";

impl Target {
    fn selected(app: &App) -> Result<Self> {
        let list = app.focus == Pane::Tree
            && app.sidebar_view == SidebarView::SourceControl
            && app.source_control.keys == KeyStop::List;
        let target = if list {
            let entry = app
                .source_control
                .selected_change
                .and_then(|i| app.source_control.entries.get(i))
                .context(CHOOSE_IMAGE)?;
            let pair = match entry.kind.section() {
                ChangeSection::Staged => Pair::Staged,
                ChangeSection::Changes | ChangeSection::Untracked => Pair::Unstaged,
                ChangeSection::Conflicts => {
                    anyhow::bail!("Resolve the image conflict before comparing versions")
                }
            };
            Self {
                root: app.scm_root(),
                name: entry.path.clone(),
                pair,
            }
        } else {
            let path = app
                .editor
                .path
                .as_deref()
                .filter(|_| !app.editor.scratch)
                .context(CHOOSE_IMAGE)?;
            let path = if path.is_absolute() {
                path.to_path_buf()
            } else {
                app.scm_root().join(path)
            };
            let root = path.parent().context(CHOOSE_IMAGE)?.to_path_buf();
            let name = path
                .file_name()
                .and_then(OsStr::to_str)
                .context(CHOOSE_IMAGE)?
                .to_owned();
            Self {
                root,
                name,
                pair: Pair::Editor,
            }
        };
        let path = Path::new(&target.name);
        ensure!(
            path.components().all(|c| matches!(c, Component::Normal(_)))
                && !target.name.chars().any(char::is_control),
            "Invalid image path"
        );
        let extension = path
            .extension()
            .and_then(OsStr::to_str)
            .unwrap_or_default()
            .to_ascii_lowercase();
        ensure!(
            matches!(
                extension.as_str(),
                "png" | "apng" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "ico" | "tiff" | "tif"
            ),
            CHOOSE_IMAGE
        );
        Ok(target)
    }

    fn disk(&self) -> Result<Option<Vec<u8>>> {
        let path = self.root.join(&self.name);
        let directory = path.parent().context("Invalid image path")?;
        let parent = match directory.canonicalize() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        ensure!(
            parent.starts_with(self.root.canonicalize()?),
            "Image path leaves the repository"
        );
        match assets::read(&path, MAX_SOURCE) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e)
                if e.downcast_ref::<std::io::Error>()
                    .is_some_and(|e| e.kind() == std::io::ErrorKind::NotFound) =>
            {
                Ok(None)
            }
            Err(e) => Err(e.context("Cannot read working tree image")),
        }
    }

    fn page(&self) -> Result<Value> {
        let blob = |revision| {
            read_preview_blob(&self.root, &self.name, revision, MAX_SOURCE)
                .map_err(anyhow::Error::msg)
        };
        let (left, right) = match self.pair {
            Pair::Editor => {
                let head = blob(BlobRevision::Head)?.context("No image at HEAD for this file")?;
                (("HEAD", Some(head)), ("Working tree", self.disk()?))
            }
            Pair::Staged => (
                ("HEAD", blob(BlobRevision::Head)?),
                ("Index", blob(BlobRevision::Index)?),
            ),
            Pair::Unstaged => (
                ("Index", blob(BlobRevision::Index)?),
                ("Working tree", self.disk()?),
            ),
        };
        pixels::page(left, right)
    }
}

impl App {
    pub(in crate::app) fn compare_git_image(&mut self) {
        let target = match Target::selected(self) {
            Ok(target) => target,
            Err(e) => {
                self.status = e.to_string();
                return;
            }
        };
        let title = format!("Compare · {}", filename(Path::new(&target.name)));
        self.open_web_view(Source::Document(Box::new(Document {
            title,
            spec: None,
            source: Some(Binding::Compare(target)),
        })));
        self.poll_documents();
    }
}

impl Render {
    pub(super) fn poll_compare(&mut self, target: &Target) -> Result<Option<Value>> {
        if let Some(job) = &self.comparison {
            let built = match job.poll() {
                Poll::Pending => return Ok(None),
                Poll::Done(result) => result,
                Poll::Died => Err(anyhow::anyhow!("Could not compare images")),
            };
            self.comparison = None;
            if !self.refresh {
                return built.map(Some);
            }
        }
        if std::mem::take(&mut self.refresh) {
            let target = target.clone();
            self.comparison = Some(Job::spawn("compare images", Start::Now, move || {
                target.page()
            })?);
        }
        Ok(None)
    }
}
