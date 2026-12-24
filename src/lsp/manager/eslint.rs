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

fn package_has_eslint_config(package: &Path) -> bool {
    let Some(text) = crate::config_layers::read_layer_file(package, &mut Vec::new()) else {
        return false;
    };
    let Ok(data) = serde_json::from_str::<Value>(&text) else {
        return false;
    };
    data.get("eslintConfig").is_some_and(Value::is_object)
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
    package_has_eslint_config(&package).then_some(package)
}

fn config_is_present(path: &Path) -> bool {
    if path.file_name().and_then(|n| n.to_str()) == Some("package.json") {
        package_has_eslint_config(path)
    } else {
        path.is_file()
    }
}

fn owner_of<'a>(target: &Path, primary: &'a Path, extra: &'a [PathBuf]) -> Option<&'a Path> {
    std::iter::once(primary)
        .chain(extra.iter().map(PathBuf::as_path))
        .filter(|dir| target.starts_with(dir))
        .max_by_key(|dir| dir.components().count())
}

fn display_relative(path: &Path, primary: &Path, extra: &[PathBuf]) -> String {
    let base = owner_of(path, primary, extra).unwrap_or(primary);
    path.strip_prefix(base)
        .ok()
        .filter(|r| !r.as_os_str().is_empty())
        .map(|r| r.display().to_string())
        .unwrap_or_else(|| {
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string())
        })
}

impl Project {
    /// The dependency may be hoisted in a monorepo, and a legacy or nested
    /// config may sit in a subdirectory below the project root. Neither
    /// search can walk above the workspace folder that owns this project.
    fn find_from(root: &Path, start: &Path, primary: &Path, extra: &[PathBuf]) -> Option<Self> {
        let owner = owner_of(root, primary, extra)?;
        let search_start = if start.starts_with(root) { start } else { root };
        let dirs = || {
            search_start
                .ancestors()
                .take_while(|p| p.starts_with(owner))
        };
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

    fn find_for_file(root: &Path, file: &Path, primary: &Path, extra: &[PathBuf]) -> Option<Self> {
        let start = file
            .parent()
            .filter(|p| p.starts_with(root))
            .unwrap_or(root);
        Self::find_from(root, start, primary, extra)
    }

    /// Convenience entry point searching directly from `root`.
    #[cfg(test)]
    fn find(root: &Path, primary: &Path, extra: &[PathBuf]) -> Option<Self> {
        Self::find_from(root, root, primary, extra)
    }

    fn is_valid_under(&self, primary: &Path, extra: &[PathBuf]) -> bool {
        let Some(owner) = owner_of(&self.root, primary, extra) else {
            return false;
        };
        self.config.starts_with(owner)
            && self.modules.starts_with(owner)
            && config_is_present(&self.config)
            && self.modules.join("eslint/package.json").is_file()
    }

    fn consent_prompt(&self, primary: &Path, extra: &[PathBuf]) -> String {
        let project = display_relative(&self.root, primary, extra);
        let config = display_relative(&self.config, primary, extra);
        let package = display_relative(&self.modules.join("eslint"), primary, extra);
        format!("Run ESLint for {project} using {config} and {package}?")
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

    pub(super) fn allowed(
        &self,
        name: &str,
        root: &Path,
        primary: &Path,
        extra: &[PathBuf],
    ) -> bool {
        name != SERVER
            || self
                .approved
                .get(root)
                .is_some_and(|project| project.is_valid_under(primary, extra))
    }

    pub(super) fn defaults(&self, name: &str, root: &Path) -> Option<Value> {
        if name != SERVER {
            return None;
        }
        self.approved.get(root).map(Project::settings)
    }
}

impl WorkerState {
    fn eslint_disabled_by_setting(&self) -> bool {
        self.settings
            .get(SERVER)
            .and_then(|s| s.get("validate"))
            .and_then(Value::as_str)
            == Some("off")
    }

    pub(super) fn eslint_allowed(&self, name: &str, root: &Path) -> bool {
        if name != SERVER {
            return true;
        }
        !self.eslint_disabled_by_setting()
            && self
                .eslint
                .allowed(name, root, &self.workspace_root, &self.extra_roots)
    }

    pub(super) fn offer_eslint(&mut self, lang: Language, root: &Path, file: &Path) {
        if !file.starts_with(root)
            || self.eslint.asked.contains(root)
            || !self
                .registry
                .for_language(lang)
                .iter()
                .any(|s| s.name == SERVER)
            || self.eslint_disabled_by_setting()
        {
            return;
        }
        let Some(project) =
            Project::find_for_file(root, file, &self.workspace_root, &self.extra_roots)
        else {
            return;
        };
        let Some(worker) = self.eslint.worker.clone() else {
            return;
        };
        let lang = self.registry.server_language(lang);
        self.eslint.asked.insert(project.root.clone());
        let (reply, answer) = oneshot::channel();
        let prompt = project.consent_prompt(&self.workspace_root, &self.extra_roots);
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
                text: prompt,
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
        let start = project.config.parent().unwrap_or(&project.root);
        if self.eslint_disabled_by_setting()
            || !project.is_valid_under(&self.workspace_root, &self.extra_roots)
            || Project::find_from(
                &project.root,
                start,
                &self.workspace_root,
                &self.extra_roots,
            )
            .as_ref()
                != Some(&project)
        {
            return;
        }
        self.eslint.approved.insert(project.root.clone(), project);
        // Reuse the late-install path. It syncs already open, possibly
        // edited documents only to the new client, then pulls diagnostics.
        self.probe_installed_servers(lang).await;
    }

    /// Retire running ESLint clients and revoke approvals whose config,
    /// package, workspace boundary, or settings are no longer eligible.
    pub(super) async fn reconcile_eslint(&mut self) {
        let has_running = self.clients.values().flatten().any(|c| c.name == SERVER);
        if self.eslint.approved.is_empty() && !has_running {
            return;
        }
        let disabled = self.eslint_disabled_by_setting();
        let invalid_roots: Vec<PathBuf> = self
            .eslint
            .approved
            .iter()
            .filter(|(_, project)| {
                disabled || !project.is_valid_under(&self.workspace_root, &self.extra_roots)
            })
            .map(|(root, _)| root.clone())
            .collect();
        for root in &invalid_roots {
            self.eslint.approved.remove(root);
            self.eslint.asked.remove(root);
        }
        let keys: Vec<ClientKey> = self
            .clients
            .iter()
            .filter(|((_, root), clients)| {
                clients.iter().any(|c| c.name == SERVER) && !self.eslint_allowed(SERVER, root)
            })
            .map(|(key, _)| key.clone())
            .collect();
        let mut changed = false;
        for key in keys {
            let mut retired = Vec::new();
            if let Some(clients) = self.clients.get_mut(&key) {
                let mut kept = Vec::with_capacity(clients.len());
                for managed in clients.drain(..) {
                    if managed.name == SERVER {
                        retired.push(managed);
                    } else {
                        kept.push(managed);
                    }
                }
                *clients = kept;
            }
            if retired.is_empty() {
                continue;
            }
            changed = true;
            if let Some(expected) = self.restarts.incomplete.get_mut(&key) {
                expected.retain(|name| name != SERVER);
                if expected.is_empty() {
                    self.restarts.incomplete.remove(&key);
                }
            }
            for (path, doc) in &self.docs {
                if doc.client_key() != key {
                    continue;
                }
                for pulled in [false, true] {
                    let _ = self.diagnostics_tx.send_to_ui(DiagnosticsUpdate {
                        path: path.clone(),
                        server: SERVER.into(),
                        diagnostics: Vec::new(),
                        pulled,
                    });
                }
            }
            for managed in retired {
                let mut client = managed.client.lock().await;
                if !client.has_exited() {
                    let _ =
                        tokio::time::timeout(std::time::Duration::from_secs(3), client.shutdown())
                            .await;
                }
            }
            self.publish_capabilities_for_key(&key);
        }
        if changed {
            self.publish_running_servers();
        }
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
    fn project_detection_discovers_nested_file_configs_and_disambiguates_consent_prompts() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let src = root.join("src");
        fs::create_dir_all(&src).unwrap();
        dependency(root);
        let nested_cfg = src.join(".eslintrc.json");
        fs::write(&nested_cfg, "{}").unwrap();
        let file = src.join("a.js");
        fs::write(&file, "").unwrap();

        // A root-only lookup misses src/.eslintrc.json, while file-anchored lookup finds it.
        assert!(Project::find(root, root, &[]).is_none());
        let found = Project::find_for_file(root, &file, root, &[]).unwrap();
        assert_eq!(found.root, root);
        assert_eq!(found.config, nested_cfg);
        assert_eq!(found.modules, root.join("node_modules"));

        // Sibling projects sharing an ancestor config produce distinct prompts.
        fs::write(root.join("eslint.config.js"), "").unwrap();
        let pkg_a = root.join("packages/a");
        let pkg_b = root.join("packages/b");
        fs::create_dir_all(&pkg_a).unwrap();
        fs::create_dir_all(&pkg_b).unwrap();
        dependency(&pkg_a);
        dependency(&pkg_b);
        let proj_a = Project::find(&pkg_a, root, &[]).unwrap();
        let proj_b = Project::find(&pkg_b, root, &[]).unwrap();
        let prompt_a = proj_a.consent_prompt(root, &[]);
        let prompt_b = proj_b.consent_prompt(root, &[]);
        assert_ne!(prompt_a, prompt_b);
        assert!(prompt_a.contains("packages/a"), "{prompt_a}");
        assert!(
            prompt_a.contains("packages/a/node_modules/eslint"),
            "{prompt_a}"
        );
        assert!(prompt_b.contains("packages/b"), "{prompt_b}");
        assert!(
            prompt_b.contains("packages/b/node_modules/eslint"),
            "{prompt_b}"
        );
    }

    #[test]
    fn the_linter_requires_consent_and_disappears_when_config_or_owner_changes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let nested = root.join("packages/web");
        fs::create_dir_all(&nested).unwrap();
        dependency(root);
        let config = root.join("eslint.config.js");
        fs::write(&config, "").unwrap();
        let registry = ServerRegistry::with_defaults();
        let mut projects = Projects::default();
        let names = |p: &Projects, target: &Path, extra: &[PathBuf], ext: &str| {
            registry
                .configs_for_root_within(
                    Language::from_extension(ext).unwrap(),
                    target,
                    owning_workspace_root(target, root, extra),
                )
                .into_iter()
                .filter(|(s, _)| p.allowed(s.name, target, root, extra))
                .map(|(s, _)| s.name)
                .collect::<Vec<_>>()
        };
        for ext in ["ts", "js", "tsx", "jsx"] {
            assert_eq!(names(&projects, root, &[], ext), ["vtsls"]);
        }
        projects
            .approved
            .insert(root.into(), Project::find(root, root, &[]).unwrap());
        projects
            .approved
            .insert(nested.clone(), Project::find(&nested, root, &[]).unwrap());
        for ext in ["ts", "js", "tsx", "jsx"] {
            assert_eq!(names(&projects, root, &[], ext), ["vtsls", SERVER]);
        }
        // Adding nested as its own workspace root revokes eligibility for hoisted root package/config.
        assert_eq!(names(&projects, &nested, &[], "ts"), ["vtsls", SERVER]);
        assert_eq!(
            names(&projects, &nested, std::slice::from_ref(&nested), "ts"),
            ["vtsls"]
        );
        assert!(!projects.allowed(SERVER, &root.join("sub"), root, &[]));
        assert!(projects.defaults("vtsls", root).is_none());
        fs::remove_file(config).unwrap();
        assert_eq!(names(&projects, root, &[], "ts"), ["vtsls"]);
    }
}
