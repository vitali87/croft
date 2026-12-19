//! Project ESLint (#1281). Opening a repository alone must not execute
//! its JavaScript. Keep the linter out of resolution and provisioning
//! until the user accepts the project's config, plugins and local package.

use super::*;
use crate::idle_wait::SendToUi;
use serde_json::{Value, json};

const SERVER: &str = "vscode-eslint-language-server";
const ALLOW: &str = "Run ESLint for this session";
const CONFIGS: &[&str] = &[
    "eslint.config.js",
    "eslint.config.mjs",
    "eslint.config.cjs",
    "eslint.config.ts",
    "eslint.config.mts",
    "eslint.config.cts",
    ".eslintrc",
    ".eslintrc.js",
    ".eslintrc.cjs",
    ".eslintrc.json",
    ".eslintrc.yaml",
    ".eslintrc.yml",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Project {
    root: PathBuf,
    config: PathBuf,
    modules: PathBuf,
}

/// The explicit whole-project command can also lint a package that
/// declares ESLint before a standalone configuration file exists.
pub(crate) fn workspace_uses_eslint(root: &Path) -> bool {
    if config_in(root).is_some() {
        return true;
    }
    let package = root.join("package.json");
    let Some(raw) = crate::config_layers::read_layer_file(&package, &mut Vec::new()) else {
        return false;
    };
    let Ok(data) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    ["dependencies", "devDependencies"]
        .iter()
        .any(|key| data.get(key).and_then(|d| d.get("eslint")).is_some())
}

fn config_in(dir: &Path) -> Option<PathBuf> {
    if let Some(path) = CONFIGS
        .iter()
        .map(|name| dir.join(name))
        .find(|p| p.is_file())
    {
        return Some(path);
    }
    let package = dir.join("package.json");
    let text = crate::config_layers::read_layer_file(&package, &mut Vec::new())?;
    let data: Value = serde_json::from_str(&text).ok()?;
    data.get("eslintConfig")
        .is_some_and(Value::is_object)
        .then_some(package)
}

impl Project {
    /// The dependency may be hoisted in a monorepo. Neither search can
    /// walk above the workspace folder that owns this project.
    fn find(root: &Path, primary: &Path, extra: &[PathBuf]) -> Option<Self> {
        let owner = std::iter::once(primary)
            .chain(extra.iter().map(PathBuf::as_path))
            .filter(|dir| root.starts_with(dir))
            .max_by_key(|dir| dir.components().count())?;
        let dirs = || root.ancestors().take_while(|p| p.starts_with(owner));
        let modules = dirs()
            .map(|d| d.join("node_modules"))
            .find(|m| m.join("eslint/package.json").is_file())?;
        let config = dirs().find_map(config_in)?;
        Some(Self {
            root: root.into(),
            modules,
            config,
        })
    }

    /// The VS Code ESLint server pulls an unsectioned object. Supply its
    /// client defaults and select the project's package and working directory.
    fn settings(&self) -> Value {
        let folder = lsp_types::Url::from_directory_path(&self.root).ok();
        json!({
            "workspaceFolder":{"name":self.root.file_name().unwrap_or_default().to_string_lossy(),"uri":folder},
            "workingDirectory":{"directory":self.root},
            "nodePath":self.modules,
            "packageManager":"npm", "validate":"on", "run":"onType", "format":false,
            "quiet":false,"onIgnoredFiles":"off","options":{},"rulesCustomizations":[],
            "problems":{"shortenToSingleLine":false},"experimental":{},
            "codeAction":{"disableRuleComment":{"enable":true,"location":"separateLine","commentStyle":"line"},
                "showDocumentation":{"enable":false}},
            "codeActionOnSave":{"mode":"all"}
        })
    }
}

#[derive(Default)]
pub(super) struct Projects {
    asked: HashSet<PathBuf>,
    approved: HashMap<PathBuf, Project>,
    // A pending answer must not keep the worker alive after a root switch.
    worker: Option<tokio_mpsc::WeakUnboundedSender<Cmd>>,
}

impl Projects {
    pub(super) fn new(worker: tokio_mpsc::WeakUnboundedSender<Cmd>) -> Self {
        Self {
            worker: Some(worker),
            ..Default::default()
        }
    }

    pub(super) fn allowed(&self, name: &str, root: &Path) -> bool {
        name != SERVER
            || self.approved.get(root).is_some_and(|project| {
                project.config.is_file() && project.modules.join("eslint/package.json").is_file()
            })
    }

    pub(super) fn defaults(&self, name: &str, root: &Path) -> Option<Value> {
        if name != SERVER {
            return None;
        }
        self.approved.get(root).map(Project::settings)
    }
}

impl WorkerState {
    pub(super) fn offer_eslint(&mut self, lang: Language, root: &Path, file: &Path) {
        if !file.starts_with(root)
            || self.eslint.asked.contains(root)
            || !self
                .registry
                .for_language(lang)
                .iter()
                .any(|s| s.name == SERVER)
            || self
                .settings
                .get(SERVER)
                .and_then(|s| s.get("validate"))
                .and_then(Value::as_str)
                == Some("off")
        {
            return;
        }
        let Some(project) = Project::find(root, &self.workspace_root, &self.extra_roots) else {
            return;
        };
        let Some(worker) = self.eslint.worker.clone() else {
            return;
        };
        let lang = self.registry.server_language(lang);
        self.eslint.asked.insert(project.root.clone());
        let (reply, answer) = oneshot::channel();
        let config = project
            .config
            .strip_prefix(&self.workspace_root)
            .unwrap_or(&project.config);
        let actions = ["Keep ESLint off", ALLOW]
            .into_iter()
            .map(|title| lsp_types::MessageActionItem {
                title: title.to_string(),
                properties: Default::default(),
            })
            .collect();
        let _ = self.progress_tx.send_to_ui(ServerUpdate {
            server: "ESLint".into(),
            event: ServerEvent::Question {
                text: format!("Run project code and plugins from {}?", config.display()),
                actions,
                reply,
            },
        });
        // Avoid holding up the type server while the prompt is open.
        tokio::spawn(async move {
            if let Ok(Some(choice)) = answer.await
                && choice.title == ALLOW
                && let Some(worker) = worker.upgrade()
            {
                let _ = worker.send(Cmd::AllowEslint { project, lang });
            }
        });
    }

    pub(super) async fn enable_eslint(&mut self, project: Project, lang: Language) {
        if Project::find(&project.root, &self.workspace_root, &self.extra_roots).as_ref()
            != Some(&project)
        {
            return;
        }
        self.eslint.approved.insert(project.root.clone(), project);
        // Reuse the late-install path. It syncs already open, possibly
        // edited documents only to the new client, then pulls diagnostics.
        self.probe_installed_servers(lang).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn dependency(dir: &Path) {
        let lib = dir.join("node_modules/eslint");
        fs::create_dir_all(&lib).unwrap();
        fs::write(lib.join("package.json"), "{}").unwrap();
    }

    #[test]
    fn project_detection_handles_flat_legacy_and_hoisted_dependencies_within_the_owner() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let nested = root.join("packages/web");
        fs::create_dir_all(&nested).unwrap();
        let find = || Project::find(&nested, root, &[]);
        fs::write(root.join("eslint.config.mts"), "").unwrap();
        assert!(find().is_none(), "no local dependency");
        dependency(root);
        let hoisted = find().unwrap();
        assert_eq!(hoisted.modules, root.join("node_modules"));
        assert_eq!(hoisted.config, root.join("eslint.config.mts"));
        assert!(Project::find(&nested, root, std::slice::from_ref(&nested)).is_none());
        fs::remove_file(hoisted.config).unwrap();
        assert!(find().is_none(), "no config");
        for name in CONFIGS {
            let cfg = nested.join(name);
            fs::write(&cfg, "").unwrap();
            assert_eq!(find().unwrap().config, cfg);
            fs::remove_file(cfg).unwrap();
        }
        let package = nested.join("package.json");
        for invalid in [
            "{",
            r#"{"description":"eslintConfig"}"#,
            r#"{"eslintConfig":false}"#,
        ] {
            fs::write(&package, invalid).unwrap();
            assert!(find().is_none());
        }
        fs::write(&package, r#"{"eslintConfig":{"rules":{}}}"#).unwrap();
        let p = find().unwrap();
        assert_eq!(p.config, package);
        let settings = p.settings();
        assert_eq!(settings["workingDirectory"]["directory"], json!(nested));
        assert_eq!(settings["nodePath"], json!(root.join("node_modules")));
    }

    #[test]
    fn the_linter_requires_consent_and_disappears_when_the_config_is_removed() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        dependency(root);
        let config = root.join("eslint.config.js");
        fs::write(&config, "").unwrap();
        let registry = ServerRegistry::with_defaults();
        let mut projects = Projects::default();
        let names = |p: &Projects, ext: &str| {
            registry
                .for_extension(ext)
                .iter()
                .filter(|s| p.allowed(s.name, root))
                .map(|s| s.name)
                .collect::<Vec<_>>()
        };
        for ext in ["ts", "js", "tsx", "jsx"] {
            assert_eq!(names(&projects, ext), ["vtsls"]);
        }
        projects
            .approved
            .insert(root.into(), Project::find(root, root, &[]).unwrap());
        for ext in ["ts", "js", "tsx", "jsx"] {
            assert_eq!(names(&projects, ext), ["vtsls", SERVER]);
        }
        assert!(!projects.allowed(SERVER, &root.join("sub")));
        assert!(projects.defaults("vtsls", root).is_none());
        fs::remove_file(config).unwrap();
        assert_eq!(names(&projects, "ts"), ["vtsls"]);
    }
}
