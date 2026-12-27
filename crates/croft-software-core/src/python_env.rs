//! Which Python a project runs under (#2810, #1373): in-tree venvs,
//! Poetry / Pipenv / Hatch / pyenv / conda discovery, per-workspace saved
//! interpreter selection, and the environment (`VIRTUAL_ENV`) passed
//! to Python language servers. Run, Debug, Debug Test, Run Test, the Python
//! language servers, tasks and the notebook kernel all ask here, so the same
//! code imports and type-checks under one and the same interpreter.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

/// The venv folder names croft looks for, in order: `uv` and `python -m
/// venv`'s usual `.venv`, then `venv` and `.env`.
pub const VENV_NAMES: [&str; 3] = [".venv", "venv", ".env"];

/// Where a discovered Python interpreter came from (#1373).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterpreterSource {
    /// Explicitly chosen for this workspace via **Python: Select Interpreter**.
    SavedWorkspace,
    /// User-level `python_interpreter` setting in `config.json`.
    UserSetting,
    /// In-tree `.venv`, `venv`, or `.env` folder.
    LocalVenv,
    /// Poetry (`poetry env info -p`).
    Poetry,
    /// Pipenv (`pipenv --venv`).
    Pipenv,
    /// Hatch's default environment, found by its folder name.
    Hatch,
    /// pyenv / pyenv-virtualenv (`.python-version`).
    Pyenv,
    /// conda (`environment.yml` / `environment.yaml` or `CONDA_PREFIX`).
    Conda,
    /// Active `VIRTUAL_ENV` environment variable.
    VirtualEnv,
    /// `python3` found on `PATH` or standard system prefixes.
    SystemPath,
}

impl InterpreterSource {
    /// Human-readable short tag for the interpreter picker.
    pub const fn label(self) -> &'static str {
        match self {
            Self::SavedWorkspace => "saved",
            Self::UserSetting => "setting",
            Self::LocalVenv => "venv",
            Self::Poetry => "poetry",
            Self::Pipenv => "pipenv",
            Self::Hatch => "hatch",
            Self::Pyenv => "pyenv",
            Self::Conda => "conda",
            Self::VirtualEnv => "VIRTUAL_ENV",
            Self::SystemPath => "system",
        }
    }
}

/// One discovered or selected Python interpreter (#1373).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PythonInterpreter {
    pub path: PathBuf,
    pub source: InterpreterSource,
    /// Short `major.minor` version when known (e.g. `"3.11"`).
    pub version: Option<String>,
    /// Short environment name when the interpreter lives in a named env
    /// (e.g. `.venv`, `oproj-py3.11`, `myenv`).
    pub env_name: Option<String>,
}

impl PythonInterpreter {
    /// Compact status-bar label (e.g. `3.11 (oproj-py3.11)` or `3.11`).
    pub fn status_label(&self) -> String {
        match (self.version.as_deref(), self.env_name.as_deref()) {
            (Some(v), Some(env)) => format!("{v} ({env})"),
            (Some(v), None) => v.to_string(),
            (None, Some(env)) => env.to_string(),
            (None, None) => self
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| String::from("python")),
        }
    }

    /// Picker row label showing version, env name, path, and source.
    pub fn picker_label(&self, active: bool) -> String {
        let mark = if active { "\u{2713} " } else { "  " };
        let head = match (self.version.as_deref(), self.env_name.as_deref()) {
            (Some(v), Some(env)) => format!("Python {v} ({env})"),
            (Some(v), None) => format!("Python {v}"),
            (None, Some(env)) => format!("Python ({env})"),
            (None, None) => String::from("Python"),
        };
        let shown = abbreviate_home(&self.path);
        format!("{mark}{head}  {shown}  [{}]", self.source.label())
    }
}

/// Environment overrides passed to Python language servers (`ty`, `ruff`,
/// `basedpyright`, `pyright`) when spawning (#1373).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PythonLspEnv {
    pub python: PathBuf,
    /// Virtual/conda environment root to pass as `VIRTUAL_ENV` (and
    /// `CONDA_PREFIX` when `conda-meta/` is present), when the interpreter
    /// belongs to an environment rather than a system prefix.
    pub virtual_env: Option<PathBuf>,
}

/// Explicit per-workspace choices saved by the user (override even `.venv`).
static WORKSPACE_EXPLICIT: RwLock<Vec<(PathBuf, PathBuf)>> = RwLock::new(Vec::new());

/// Background-discovered per-workspace interpreters (Poetry, Pipenv, Hatch,
/// pyenv, conda, VIRTUAL_ENV, CONDA_PREFIX).
static WORKSPACE_DISCOVERED: RwLock<Vec<(PathBuf, PathBuf)>> = RwLock::new(Vec::new());

/// The workspace folders open side by side. A folder added inside another is
/// its own workspace: it never takes the outer one's interpreter.
static WORKSPACE_FOLDERS: RwLock<Vec<PathBuf>> = RwLock::new(Vec::new());

/// User-level `python_interpreter` setting fallback.
#[cfg(not(any(test, feature = "test-hooks")))]
static USER_DEFAULT: RwLock<Option<PathBuf>> = RwLock::new(None);
#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    static USER_DEFAULT: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

fn canonical_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn set_in_map(map: &RwLock<Vec<(PathBuf, PathBuf)>>, root: &Path, interpreter: Option<PathBuf>) {
    set_key_in_map(map, canonical_key(root), root, interpreter);
}

fn set_key_in_map(
    map: &RwLock<Vec<(PathBuf, PathBuf)>>,
    key: PathBuf,
    root: &Path,
    interpreter: Option<PathBuf>,
) {
    let mut all = map.write().unwrap_or_else(|e| e.into_inner());
    all.retain(|(r, _)| *r != key && r != root);
    if let Some(py) = interpreter {
        all.push((key, py));
    }
}

fn lookup_in_map(map: &RwLock<Vec<(PathBuf, PathBuf)>>, path: &Path) -> Option<PathBuf> {
    let key = canonical_key(path);
    let owner = WORKSPACE_FOLDERS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|folder| key.starts_with(folder))
        .map(|folder| folder.as_os_str().len())
        .max()
        .unwrap_or(0);
    let all = map.read().unwrap_or_else(|e| e.into_inner());
    all.iter()
        .filter(|(root, _)| key.starts_with(root) || path.starts_with(root))
        .filter(|(root, _)| root.as_os_str().len() >= owner)
        .max_by_key(|(root, _)| root.as_os_str().len())
        .map(|(_, py)| py.clone())
}

/// Register (or clear with `None`) the user's explicit Python interpreter
/// override for `root`. Overrides in-tree `.venv` folders too.
pub fn set_workspace_explicit(root: &Path, interpreter: Option<PathBuf>) {
    set_in_map(&WORKSPACE_EXPLICIT, root, interpreter);
}

/// Register (or clear with `None`) the background-discovered Python
/// interpreter for `root` (Poetry / Pipenv / Hatch / pyenv / conda).
pub fn set_workspace_discovered(root: &Path, interpreter: Option<PathBuf>) {
    set_in_map(&WORKSPACE_DISCOVERED, root, interpreter);
}

/// Register `root` as a workspace folder of its own, until
/// [`clear_workspace`].
pub fn add_workspace_folder(root: &Path) {
    add_workspace_key(canonical_key(root));
}

fn add_workspace_key(key: PathBuf) {
    let mut folders = WORKSPACE_FOLDERS.write().unwrap_or_else(|e| e.into_inner());
    if !folders.contains(&key) {
        folders.push(key);
    }
}

/// Forget `root` as a workspace folder, with both its explicit and its
/// discovered interpreter.
pub fn clear_workspace(root: &Path) {
    let key = canonical_key(root);
    WORKSPACE_FOLDERS
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|folder| folder != &key && folder != root);
    set_workspace_explicit(root, None);
    set_workspace_discovered(root, None);
}

/// Set (or clear with `None`) the user-level `python_interpreter` fallback.
pub fn set_user_default(interpreter: Option<PathBuf>) {
    #[cfg(not(any(test, feature = "test-hooks")))]
    {
        *USER_DEFAULT.write().unwrap_or_else(|e| e.into_inner()) = interpreter;
    }
    #[cfg(any(test, feature = "test-hooks"))]
    USER_DEFAULT.with(|slot| *slot.borrow_mut() = interpreter);
}

/// The user-level `python_interpreter` fallback, when configured and runnable.
pub fn user_default_interpreter() -> Option<PathBuf> {
    configured_user_default().filter(|p| usable_default(p))
}

fn usable_default(python: &Path) -> bool {
    python.is_absolute() && crate::proc::find::runnable(python)
}

/// The user-level `python_interpreter` fallback as configured, without
/// looking at the disk.
pub fn configured_user_default() -> Option<PathBuf> {
    #[cfg(not(any(test, feature = "test-hooks")))]
    let configured = USER_DEFAULT
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    #[cfg(any(test, feature = "test-hooks"))]
    let configured = USER_DEFAULT.with(|slot| slot.borrow().clone());
    configured
}

/// The default interpreter the `python_interpreter` setting names, `~/`
/// expanded.
pub fn user_default_of(setting: Option<&str>) -> Option<PathBuf> {
    let setting = setting.map(str::trim).filter(|s| !s.is_empty())?;
    match (setting.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => Some(PathBuf::from(home).join(rest)),
        _ => Some(PathBuf::from(setting)),
    }
}

/// What opening a folder as a workspace root needs to know about its Python.
/// Looking it up reads the folder, which may be on a mount that does not
/// answer, so a worker does that; [`Self::install`] touches no disk (#3121).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderPython {
    pub root: PathBuf,
    key: PathBuf,
    /// The interpreter saved for the folder.
    saved: Option<PathBuf>,
    /// The status-bar label of the interpreter it runs under.
    pub label: String,
}

impl FolderPython {
    /// For a folder about to open: like [`resolve_workspace_python`] for one
    /// with nothing chosen or discovered yet, with its saved choice in force.
    /// `user_default` is [`configured_user_default`], `path_var` is `PATH`.
    pub fn look_up(
        root: &Path,
        saved_store: Option<&Path>,
        user_default: Option<&Path>,
        path_var: Option<&OsStr>,
    ) -> Self {
        let saved = saved_store
            .and_then(|store| saved_interpreter_for(store, root))
            .filter(|python| crate::proc::find::runnable(python));
        let label = saved
            .clone()
            .or_else(|| venv_python_in(root))
            .or_else(|| {
                user_default
                    .filter(|p| usable_default(p))
                    .map(Path::to_path_buf)
            })
            .or_else(|| crate::proc::find::on_path_in("python3", path_var))
            .map_or_else(
                || String::from("python3"),
                |python| describe_interpreter(python, InterpreterSource::SystemPath).status_label(),
            );
        Self {
            root: root.to_path_buf(),
            key: canonical_key(root),
            saved,
            label,
        }
    }

    /// Register the folder and its saved interpreter.
    pub fn install(&self) {
        add_workspace_key(self.key.clone());
        if self.saved.is_some() {
            set_key_in_map(
                &WORKSPACE_EXPLICIT,
                self.key.clone(),
                &self.root,
                self.saved.clone(),
            );
        }
    }
}

/// Explicitly selected Python interpreter for `root` (or an ancestor workspace
/// root), when runnable.
pub fn explicit_interpreter(root: &Path) -> Option<PathBuf> {
    lookup_in_map(&WORKSPACE_EXPLICIT, root).filter(|p| crate::proc::find::runnable(p))
}

/// Background-discovered external Python interpreter for `root`, when runnable.
pub fn discovered_interpreter(root: &Path) -> Option<PathBuf> {
    lookup_in_map(&WORKSPACE_DISCOVERED, root).filter(|p| crate::proc::find::runnable(p))
}

/// The python of a venv directly in `dir`, by [`VENV_NAMES`]' order.
pub fn venv_python_in(dir: &Path) -> Option<PathBuf> {
    venv_dir_in(dir).map(|venv| venv.join("bin/python"))
}

/// The venv folder directly in `dir` (`<dir>/.venv`, `<dir>/venv`, or
/// `<dir>/.env`) whose `bin/python` is runnable (#1372).
pub fn venv_dir_in(dir: &Path) -> Option<PathBuf> {
    VENV_NAMES
        .iter()
        .map(|name| dir.join(name))
        .find(|venv| crate::proc::find::runnable(&venv.join("bin/python")))
}

/// The venv nearest `start`, walking up to and including `workspace_root`:
/// its python and the folder holding it, the natural folder to run in.
///
/// The walk stops at `workspace_root`: a venv that lives ABOVE the workspace
/// would belong to a different project the user has not opened, and using it
/// silently would surprise them.
pub fn nearest_venv(start: &Path, workspace_root: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut probe = start.to_path_buf();
    loop {
        if let Some(py) = venv_python_in(&probe) {
            return Some((py, probe));
        }
        if probe == workspace_root {
            return None;
        }
        match probe.parent() {
            Some(parent) if parent != probe => {
                if !parent.starts_with(workspace_root) && parent != workspace_root {
                    return None;
                }
                probe = parent.to_path_buf();
            }
            _ => return None,
        }
    }
}

/// Resolve the active workspace Python interpreter (without falling back to
/// system `python3` on `PATH`): explicit workspace choice -> in-tree venv ->
/// discovered external env (Poetry/Pipenv/Hatch/pyenv/conda) -> user setting.
pub fn active_project_python(root: &Path) -> Option<PathBuf> {
    explicit_interpreter(root)
        .or_else(|| venv_python_in(root))
        .or_else(|| discovered_interpreter(root))
        .or_else(user_default_interpreter)
}

/// One path for a command that the terminal will execute. Take no chances
/// with control bytes, newlines or non-UTF-8 paths.
pub fn quote_path(path: &Path) -> Option<std::borrow::Cow<'_, str>> {
    path.to_str()
        .filter(|p| !p.chars().any(char::is_control))
        .and_then(|p| shlex::try_quote(p).ok())
}

/// Resolve the Python interpreter for `root` with `path_var` as `PATH`:
/// explicit workspace choice -> in-tree venv -> discovered external env ->
/// user setting -> `python3` on `path_var`.
pub fn resolve_workspace_python(root: &Path, path_var: Option<&OsStr>) -> Option<PathBuf> {
    active_project_python(root).or_else(|| crate::proc::find::on_path_in("python3", path_var))
}

/// Resolve the Python interpreter for code in `dir` under `workspace_root`:
/// explicit workspace choice ALWAYS overrides even an in-tree `.venv` (#1373);
/// otherwise the nearest in-tree venv up to `workspace_root`, then discovered
/// external env, user setting, or `python3` on `path_var`.
pub fn resolve_python_for(
    dir: &Path,
    workspace_root: &Path,
    path_var: Option<&OsStr>,
) -> Option<PathBuf> {
    explicit_interpreter(workspace_root)
        .or_else(|| nearest_venv(dir, workspace_root).map(|(py, _)| py))
        .or_else(|| discovered_interpreter(workspace_root))
        .or_else(user_default_interpreter)
        .or_else(|| crate::proc::find::on_path_in("python3", path_var))
}

/// Environment overrides (`VIRTUAL_ENV`) for a Python language server spawned
/// at `root` (#1373). Returns `None` when no workspace-specific or
/// user-configured interpreter is active, leaving the inherited process
/// environment untouched.
pub fn lsp_env_for_root(root: &Path) -> Option<PythonLspEnv> {
    let py = active_project_python(root)?;
    let virtual_env = env_root_for_python(&py);
    Some(PythonLspEnv {
        python: py,
        virtual_env,
    })
}

/// If `python` lives in a virtual/conda/pyenv environment (`<env>/bin/python`),
/// return `<env>`. Returns `None` for standard system prefixes (`/usr`,
/// `/usr/local`, `/opt/homebrew`, `/`).
pub fn env_root_for_python(python: &Path) -> Option<PathBuf> {
    let bin = python.parent()?;
    if bin.file_name().and_then(OsStr::to_str) != Some("bin") {
        return None;
    }
    let root = bin.parent()?;
    if root.join("pyvenv.cfg").is_file() || root.join("conda-meta").is_dir() {
        return Some(root.to_path_buf());
    }
    let root_str = root.to_string_lossy();
    if matches!(
        root_str.as_ref(),
        "" | "/" | "/usr" | "/usr/local" | "/opt/homebrew" | "/opt/local"
    ) {
        return None;
    }
    // Non-system `<env>/bin/python` (e.g. pyenv version or custom venv without
    // pyvenv.cfg in a synthetic test fixture).
    Some(root.to_path_buf())
}

/// Short environment name for display (e.g. `.venv`, `oproj-py3.11`, `oenv`).
pub fn env_name_for_python(python: &Path) -> Option<String> {
    let root = env_root_for_python(python)?;
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
}

/// The most [`read_small`] reads.
const LIMIT: usize = 1024 * 1024;

/// Only read small regular files. Environment markers in a project can be
/// malformed, unexpectedly large or named pipes.
pub fn read_small(path: &Path) -> std::io::Result<String> {
    use std::io::{Error, ErrorKind, Read};
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(Error::new(
            ErrorKind::InvalidData,
            "expected a regular file",
        ));
    }
    let mut text = String::new();
    file.take((LIMIT + 1) as u64).read_to_string(&mut text)?;
    if text.len() > LIMIT {
        return Err(Error::new(ErrorKind::InvalidData, "file too large"));
    }
    Ok(text)
}

/// Read `<config_dir>/python_interpreters.json` mapping canonical workspace
/// root strings to explicitly selected interpreter paths.
fn load_saved_interpreters(store_path: &Path) -> std::io::Result<BTreeMap<String, PathBuf>> {
    use std::io::{Error, ErrorKind};
    if store_path.is_symlink() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "unexpected interpreter store symlink",
        ));
    }
    match read_small(store_path) {
        Ok(raw) => serde_json::from_str(&raw).map_err(Error::other),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(e),
    }
}

/// Look up the explicitly saved interpreter for `root` in `store_path`.
pub fn saved_interpreter_for(store_path: &Path, root: &Path) -> Option<PathBuf> {
    let map = load_saved_interpreters(store_path).ok()?;
    let key = canonical_key(root).display().to_string();
    map.get(&key)
        .or_else(|| map.get(&root.display().to_string()))
        .cloned()
}

/// Persist (or remove with `None`) the user's explicit interpreter choice for
/// `root` in `store_path` (`<config_dir>/python_interpreters.json`).
pub fn save_workspace_interpreter(
    store_path: &Path,
    root: &Path,
    interpreter: Option<&Path>,
) -> std::io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    if let Some(parent) = store_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Concurrent Croft windows must not overwrite each other's selections.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .mode(0o600)
        .open(store_path.with_extension("lock"))?;
    lock.try_lock().map_err(std::io::Error::other)?;
    let saved = store_interpreter(store_path, root, interpreter);
    // Not left to the close: a program started meanwhile holds a copy of the
    // file until it runs, and the lock with it.
    let _ = lock.unlock();
    saved
}

/// [`save_workspace_interpreter`], for the holder of the store's lock.
fn store_interpreter(
    store_path: &Path,
    root: &Path,
    interpreter: Option<&Path>,
) -> std::io::Result<()> {
    let mut map = load_saved_interpreters(store_path)?;
    let key = canonical_key(root).display().to_string();
    let raw_key = root.display().to_string();
    map.remove(&raw_key);
    match interpreter {
        Some(py) => {
            map.insert(key, py.to_path_buf());
        }
        None => {
            map.remove(&key);
        }
    }
    let body = serde_json::to_vec_pretty(&map).map_err(std::io::Error::other)?;
    // No window could read it back, not even to take a choice out again.
    if body.len() > LIMIT {
        return Err(std::io::Error::other("too many saved interpreters"));
    }
    crate::session_state::write_private_atomically(store_path, &body)
        .map_err(|e| std::io::Error::other(e.to_string()))
}

/// Environment inputs for [`discover_interpreters`], allowing tests to pass
/// deterministic `PATH`, `HOME`, `VIRTUAL_ENV`, `CONDA_PREFIX`, `PYENV_ROOT`
/// without mutating process-global environment variables.
#[derive(Clone, Debug, Default)]
pub struct DiscoveryEnv {
    pub path: Option<std::ffi::OsString>,
    pub home: Option<PathBuf>,
    pub virtual_env: Option<PathBuf>,
    pub conda_prefix: Option<PathBuf>,
    pub conda_exe: Option<PathBuf>,
    pub pyenv_root: Option<PathBuf>,
    /// `HATCH_DATA_DIR`, then `XDG_DATA_HOME`: where Hatch keeps its
    /// environments.
    pub hatch_data: Option<PathBuf>,
    pub xdg_data: Option<PathBuf>,
}

impl DiscoveryEnv {
    /// Capture the current process environment.
    pub fn current() -> Self {
        Self {
            path: std::env::var_os("PATH"),
            home: std::env::var_os("HOME").map(PathBuf::from),
            virtual_env: std::env::var_os("VIRTUAL_ENV").map(PathBuf::from),
            conda_prefix: std::env::var_os("CONDA_PREFIX").map(PathBuf::from),
            conda_exe: std::env::var_os("CONDA_EXE").map(PathBuf::from),
            pyenv_root: std::env::var_os("PYENV_ROOT").map(PathBuf::from),
            hatch_data: std::env::var_os("HATCH_DATA_DIR").map(PathBuf::from),
            xdg_data: std::env::var_os("XDG_DATA_HOME").map(PathBuf::from),
        }
    }
}

/// Discover Python interpreters for `root` in priority order (#1373):
/// A saved choice wins, followed by local venvs, Poetry, Pipenv, Hatch,
/// pyenv, conda, active environments, the user fallback and system Python.
///
/// Runs external tools only when their marker files exist; intended to be
/// called off the UI thread and cached per workspace. It runs when a folder
/// is opened, before anyone has trusted it, so nothing here may run the
/// repository's own code: Poetry loads no plugins (it would import those in
/// the project's `.poetry/plugins`) and is not asked where it would start a
/// Python the project brings along, and Hatch, whose every command imports the
/// project's environment collectors, is never started.
pub fn discover_interpreters(
    root: &Path,
    saved_workspace: Option<&Path>,
    user_setting: Option<&Path>,
    env: &DiscoveryEnv,
) -> Vec<PythonInterpreter> {
    let mut found: Vec<PythonInterpreter> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();

    let mut push = |path: PathBuf, source: InterpreterSource| {
        if !crate::proc::find::runnable(&path) {
            return;
        }
        // Different venvs often symlink their python executables to the
        // very same binary. Only the directory identifies the environment.
        if !path.is_absolute() || !seen.insert(path.clone()) {
            return;
        }
        let version = probe_python_version(&path);
        let env_name = env_name_for_python(&path);
        found.push(PythonInterpreter {
            path,
            source,
            version,
            env_name,
        });
    };

    // Explicit saved choice for this workspace.
    if let Some(saved) = saved_workspace {
        push(saved.to_path_buf(), InterpreterSource::SavedWorkspace);
    }

    // In-tree venvs (.venv, venv, .env).
    for name in VENV_NAMES {
        let py = root.join(name).join("bin").join("python");
        push(py, InterpreterSource::LocalVenv);
    }

    let pyproject = read_small(&root.join("pyproject.toml")).ok();

    // Poetry: only when `poetry.lock` or `[tool.poetry]` is present.
    if (root.join("poetry.lock").is_file()
        || pyproject
            .as_deref()
            .is_some_and(|s| s.contains("[tool.poetry]")))
        && !poetry_may_run_a_local_python(root)
        && let Some(prefix) =
            run_tool_stdout(root, "poetry", &["--no-plugins", "env", "info", "-p"], env)
        && let Some(py) = env_bin_python(Path::new(&prefix))
    {
        push(py, InterpreterSource::Poetry);
    }

    // Pipenv: only when `Pipfile` or `Pipfile.lock` is present.
    if (root.join("Pipfile").is_file() || root.join("Pipfile.lock").is_file())
        && let Some(prefix) = run_tool_stdout(root, "pipenv", &["--venv"], env)
        && let Some(py) = env_bin_python(Path::new(&prefix))
    {
        push(py, InterpreterSource::Pipenv);
    }

    // Hatch: only when `[tool.hatch` is in `pyproject.toml`.
    if let Some(text) = pyproject.as_deref().filter(|s| s.contains("[tool.hatch"))
        && let Some(prefix) = hatch_env_dir(root, text, env)
        && let Some(py) = env_bin_python(&prefix)
    {
        push(py, InterpreterSource::Hatch);
    }

    // pyenv / pyenv-virtualenv via `.python-version`.
    if let Some(py) = discover_pyenv(root, env) {
        push(py, InterpreterSource::Pyenv);
    }

    // conda via `environment.yml` / `environment.yaml`.
    if let Some(py) = discover_conda_from_manifest(root, env) {
        push(py, InterpreterSource::Conda);
    }

    // Inherited VIRTUAL_ENV and CONDA_PREFIX.
    if let Some(venv) = env.virtual_env.as_deref()
        && let Some(py) = env_bin_python(venv)
    {
        push(py, InterpreterSource::VirtualEnv);
    }
    if let Some(conda) = env.conda_prefix.as_deref()
        && let Some(py) = env_bin_python(conda)
    {
        push(py, InterpreterSource::Conda);
    }

    // User fallback comes after project-specific environments.
    if let Some(setting) = user_setting {
        push(
            expand_tilde(setting, env.home.as_deref()),
            InterpreterSource::UserSetting,
        );
    }

    // System `python3` on PATH (plus common fallback prefixes).
    if let Some(py) = crate::proc::find::on_path_in("python3", env.path.as_deref()) {
        push(py, InterpreterSource::SystemPath);
    }
    for dir in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        let candidate = Path::new(dir).join("python3");
        push(candidate, InterpreterSource::SystemPath);
    }

    found
}

/// Whether `poetry env info` in `root` could run a Python the repository put
/// there. Poetry starts the environment it finds to ask for its base, and that
/// is a `.venv` beside the project file, in `root` or above it, or wherever
/// the project's own `poetry.toml` says environments are kept.
fn poetry_may_run_a_local_python(root: &Path) -> bool {
    root.ancestors().any(|dir| {
        let there = |name: &str| dir.join(name).symlink_metadata().is_ok();
        there(".venv") || there("poetry.toml")
    })
}

/// Build a single [`PythonInterpreter`] descriptor for a known path and source
/// (used when the user enters a custom path via **Python: Select Interpreter**).
pub fn describe_interpreter(path: PathBuf, source: InterpreterSource) -> PythonInterpreter {
    let version = probe_python_version(&path);
    let env_name = env_name_for_python(&path);
    PythonInterpreter {
        path,
        source,
        version,
        env_name,
    }
}

fn env_bin_python(prefix: &Path) -> Option<PathBuf> {
    for name in ["python", "python3"] {
        let candidate = prefix.join("bin").join(name);
        if crate::proc::find::runnable(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn expand_tilde(path: &Path, home: Option<&Path>) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix("~/")
        && let Some(home) = home
    {
        return home.join(rest);
    }
    path.to_path_buf()
}

/// The entries of `path` a discovery tool may look programs up in, itself
/// included: absolute ones outside `root`. An empty or relative entry is the
/// folder the tool runs in, so a repository could supply its `bash`. `None`
/// when nothing is left, since an empty `PATH` means that folder too.
fn path_outside(root: &Path, path: &OsStr) -> Option<std::ffi::OsString> {
    let real_root = canonical_key(root);
    let kept: Vec<PathBuf> = std::env::split_paths(path)
        .filter(|dir| {
            dir.is_absolute()
                && !dir.starts_with(root)
                && !canonical_key(dir).starts_with(&real_root)
        })
        .collect();
    if kept.is_empty() {
        return None;
    }
    std::env::join_paths(kept).ok()
}

fn run_tool_stdout(root: &Path, tool: &str, args: &[&str], env: &DiscoveryEnv) -> Option<String> {
    use crate::proc::{Apart, Bounded, Keep};
    let path = path_outside(root, env.path.as_deref()?)?;
    let program = crate::proc::find::on_path_in(tool, Some(&path))?;
    // A link on `PATH` can still lead into the workspace.
    if canonical_key(&program).starts_with(canonical_key(root)) {
        return None;
    }
    let mut cmd = crate::proc::command_at(tool, &program);
    cmd.args(args).current_dir(root).env("PATH", path);
    if let Some(home) = &env.home {
        cmd.env("HOME", home);
    }
    let out = Bounded {
        stdout: Keep::All { cap: 16 * 1024 },
        stderr: Keep::Nothing,
        limit: std::time::Duration::from_secs(4),
        apart: Apart::Session,
        retry_busy: true,
    }
    .run(&mut cmd)
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let bytes = out.stdout.into_bytes();
    let text = std::str::from_utf8(&bytes).ok()?;
    text.lines()
        .map(str::trim)
        .find(|line| Path::new(line).is_absolute())
        .map(str::to_string)
}

/// Where Hatch keeps the default environment of the project at `root`, what
/// `hatch env find` prints: `<data>/env/virtual/<project>/<id>/<project>`,
/// the id being the start of a hash of the project's path. Worked out here
/// because running Hatch would import the repository's own plugins.
fn hatch_env_dir(root: &Path, pyproject: &str, env: &DiscoveryEnv) -> Option<PathBuf> {
    use base64::Engine;
    use sha2::Digest;
    let table = pyproject.parse::<toml::Table>().ok()?;
    let name = match table.get("project").and_then(|p| p.get("name")) {
        Some(name) => name.as_str()?,
        None => root.file_name()?.to_str()?,
    };
    // PEP 503: each run of `-`, `_` and `.` is one `-`.
    let mut project = String::new();
    for c in name.chars() {
        match c {
            '-' | '_' | '.' if project.ends_with('-') => {}
            '-' | '_' | '.' => project.push('-'),
            '/' | '\\' => return None,
            c => project.extend(c.to_lowercase()),
        }
    }
    if project.is_empty() {
        return None;
    }
    let path = root.to_str()?;
    let digest = if cfg!(target_os = "macos") {
        sha2::Sha256::digest(path.to_lowercase())
    } else {
        sha2::Sha256::digest(path)
    };
    let id = base64::engine::general_purpose::URL_SAFE.encode(digest);
    let data = match env.hatch_data.clone() {
        Some(dir) => dir,
        None if cfg!(target_os = "macos") => {
            env.home.as_ref()?.join("Library/Application Support/hatch")
        }
        None => match env.xdg_data.clone() {
            Some(dir) => dir.join("hatch"),
            None => env.home.as_ref()?.join(".local/share/hatch"),
        },
    };
    let dir = data.join("env/virtual").join(&project).join(&id[..8]);
    Some(dir.join(&project))
}

fn discover_pyenv(root: &Path, env: &DiscoveryEnv) -> Option<PathBuf> {
    let raw = read_small(&root.join(".python-version")).ok()?;
    let ver = raw
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))?;
    // Refuse path traversal inside a repo-controlled `.python-version`.
    if ver.contains('/') || ver.contains('\\') || ver == "." || ver == ".." {
        return None;
    }
    let pyenv_root = env
        .pyenv_root
        .clone()
        .or_else(|| env.home.as_ref().map(|h| h.join(".pyenv")));
    if let Some(pr) = pyenv_root
        && let Some(py) = env_bin_python(&pr.join("versions").join(ver))
    {
        return Some(py);
    }
    if let Some(which) = run_tool_stdout(root, "pyenv", &["which", "python"], env) {
        let p = PathBuf::from(which);
        if crate::proc::find::runnable(&p) {
            return Some(p);
        }
    }
    None
}

fn discover_conda_from_manifest(root: &Path, env: &DiscoveryEnv) -> Option<PathBuf> {
    let text = read_small(&root.join("environment.yml"))
        .or_else(|_| read_small(&root.join("environment.yaml")))
        .ok()?;
    let name = parse_conda_env_name(&text)?;
    if name.contains('/') || name.contains('\\') || name == "." || name == ".." {
        return None;
    }
    // Check active CONDA_PREFIX first if it matches the named env.
    if let Some(prefix) = env.conda_prefix.as_deref()
        && prefix.file_name().and_then(OsStr::to_str) == Some(name.as_str())
        && let Some(py) = env_bin_python(prefix)
    {
        return Some(py);
    }
    let mut conda_roots: Vec<PathBuf> = Vec::new();
    if let Some(exe) = env.conda_exe.as_deref()
        && let Some(base) = exe.parent().and_then(Path::parent)
    {
        conda_roots.push(base.to_path_buf());
    }
    if let Some(home) = env.home.as_deref() {
        for sub in [
            "miniforge3",
            "mambaforge",
            "miniconda3",
            "anaconda3",
            "conda",
            ".conda",
        ] {
            conda_roots.push(home.join(sub));
        }
    }
    for base in conda_roots {
        if let Some(py) = env_bin_python(&base.join("envs").join(&name)) {
            return Some(py);
        }
    }
    None
}

fn parse_conda_env_name(yaml: &str) -> Option<String> {
    for line in yaml.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("name:") {
            let val = rest.split('#').next().unwrap_or("").trim();
            let unquoted = val
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
                .unwrap_or(val);
            if !unquoted.is_empty() {
                return Some(unquoted.to_string());
            }
        }
    }
    None
}

/// Read version metadata without executing a workspace's Python on open.
/// Some conda and system layouts expose the version in a symlink target.
fn probe_python_version(python: &Path) -> Option<String> {
    if let Some(root) = env_root_for_python(python)
        && let Ok(cfg) = read_small(&root.join("pyvenv.cfg"))
        && let Some(ver) = parse_pyvenv_version(&cfg)
    {
        return Some(ver);
    }
    let target = canonical_key(python);
    parse_major_minor(target.file_name()?.to_str()?.strip_prefix("python")?)
}

fn parse_pyvenv_version(cfg: &str) -> Option<String> {
    for line in cfg.lines() {
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if (key == "version" || key == "version_info")
            && let Some(mm) = parse_major_minor(v)
        {
            return Some(mm);
        }
    }
    None
}

fn parse_major_minor(text: &str) -> Option<String> {
    for token in text.split_whitespace() {
        let mut parts = token.split('.');
        let (Some(major), Some(minor)) = (parts.next(), parts.next()) else {
            continue;
        };
        if !major.is_empty()
            && !minor.is_empty()
            && major.bytes().all(|b| b.is_ascii_digit())
            && minor.bytes().all(|b| b.is_ascii_digit())
        {
            return Some(format!("{major}.{minor}"));
        }
    }
    None
}

fn abbreviate_home(path: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        if home.is_absolute()
            && let Ok(rest) = path.strip_prefix(&home)
        {
            return format!("~/{}", rest.display());
        }
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn make_fake_exec(path: &Path, body: &str) {
        use std::os::unix::fs::PermissionsExt;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
        let mut perms = std::fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(path, perms).unwrap();
    }

    #[cfg(unix)]
    fn make_fake_venv(env_dir: &Path, version: &str) -> PathBuf {
        std::fs::create_dir_all(env_dir.join("bin")).unwrap();
        std::fs::write(env_dir.join("pyvenv.cfg"), format!("version = {version}\n")).unwrap();
        let py = env_dir.join("bin").join("python");
        make_fake_exec(&py, &format!("#!/bin/sh\necho 'Python {version}'\n"));
        py
    }

    #[cfg(unix)]
    #[test]
    fn discovery_with_fake_poetry_on_path_returns_poetry_interpreter() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("oproj");
        let poetry_env = tmp.path().join("oproj-py3.11");
        let fake_bin = tmp.path().join("bin");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join("poetry.lock"), "").unwrap();
        let poetry_py = make_fake_venv(&poetry_env, "3.11.8");
        make_fake_exec(
            &fake_bin.join("poetry"),
            &format!("#!/bin/sh\necho '{}'\n", poetry_env.display()),
        );

        let env = DiscoveryEnv {
            path: Some(fake_bin.as_os_str().to_os_string()),
            home: Some(tmp.path().to_path_buf()),
            ..Default::default()
        };
        let found = discover_interpreters(&ws, None, None, &env);
        let first = found.first().expect("poetry interpreter discovered");
        assert_eq!(first.path, poetry_py);
        assert_eq!(first.source, InterpreterSource::Poetry);
        assert_eq!(first.version.as_deref(), Some("3.11"));
        assert_eq!(first.env_name.as_deref(), Some("oproj-py3.11"));
        assert_eq!(first.status_label(), "3.11 (oproj-py3.11)");
    }

    /// A tool started by discovery never finds a program in the workspace it
    /// runs in, though the user's `PATH` has an entry meaning that folder.
    #[cfg(unix)]
    #[test]
    fn discovery_tools_get_no_workspace_path_entry() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("project");
        let tools = tmp.path().join("tools");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::write(ws.join(".python-version"), "3.99.0\n").unwrap();
        let py = make_fake_venv(&tmp.path().join("versions/3.99.0"), "3.99.0");
        make_fake_exec(&ws.join("helper"), "#!/bin/sh\ntouch ran-from-workspace\n");
        make_fake_exec(
            &tools.join("pyenv"),
            &format!("#!/bin/sh\nhelper\necho '{}'\n", py.display()),
        );
        let discover = |path: String| {
            let env = DiscoveryEnv {
                path: Some(path.into()),
                home: Some(tmp.path().join("home")),
                ..Default::default()
            };
            discover_pyenv(&ws, &env)
        };
        let (tools, ws) = (tools.display(), ws.display());
        for path in [
            format!("{tools}:/usr/bin:/bin:."),
            format!(":{tools}:/usr/bin:/bin"),
            format!("{ws}:{tools}:/usr/bin:/bin"),
        ] {
            assert_eq!(discover(path), Some(py.clone()));
        }
        assert_eq!(discover(String::from(".:")), None);
        assert!(!tmp.path().join("project/ran-from-workspace").exists());
    }

    #[cfg(unix)]
    #[test]
    fn discovery_supports_pipenv_pyenv_conda_and_hatch() {
        let tmp = tempfile::tempdir().unwrap();
        let fake_bin = tmp.path().join("bin");

        // Pipenv
        let ws_pipenv = tmp.path().join("p_pipenv");
        let pipenv_dir = tmp.path().join("pipenv-venv");
        std::fs::create_dir_all(&ws_pipenv).unwrap();
        std::fs::write(ws_pipenv.join("Pipfile"), "").unwrap();
        let pipenv_py = make_fake_venv(&pipenv_dir, "3.12.1");
        make_fake_exec(
            &fake_bin.join("pipenv"),
            &format!("#!/bin/sh\necho '{}'\n", pipenv_dir.display()),
        );
        let env = DiscoveryEnv {
            path: Some(fake_bin.as_os_str().to_os_string()),
            home: Some(tmp.path().to_path_buf()),
            ..Default::default()
        };
        let found = discover_interpreters(&ws_pipenv, None, None, &env);
        assert_eq!(found[0].path, pipenv_py);
        assert_eq!(found[0].source, InterpreterSource::Pipenv);

        // pyenv via .python-version
        let ws_pyenv = tmp.path().join("p_pyenv");
        let pyenv_root = tmp.path().join(".pyenv");
        std::fs::create_dir_all(&ws_pyenv).unwrap();
        std::fs::write(ws_pyenv.join(".python-version"), "my-3.11\n").unwrap();
        let pyenv_py = make_fake_venv(&pyenv_root.join("versions").join("my-3.11"), "3.11.5");
        let env_pyenv = DiscoveryEnv {
            path: Some(fake_bin.as_os_str().to_os_string()),
            home: Some(tmp.path().to_path_buf()),
            pyenv_root: Some(pyenv_root),
            ..Default::default()
        };
        let found = discover_interpreters(&ws_pyenv, None, None, &env_pyenv);
        assert_eq!(found[0].path, pyenv_py);
        assert_eq!(found[0].source, InterpreterSource::Pyenv);

        // conda via environment.yml
        let ws_conda = tmp.path().join("p_conda");
        let conda_env = tmp.path().join("miniforge3").join("envs").join("ml");
        std::fs::create_dir_all(&ws_conda).unwrap();
        std::fs::write(
            ws_conda.join("environment.yml"),
            "name: ml\ndependencies:\n",
        )
        .unwrap();
        std::fs::create_dir_all(conda_env.join("conda-meta")).unwrap();
        let conda_py = conda_env.join("bin").join("python");
        make_fake_exec(&conda_py, "#!/bin/sh\necho 'Python 3.10.14'\n");
        let found = discover_interpreters(&ws_conda, None, None, &env);
        assert_eq!(found[0].path, conda_py);
        assert_eq!(found[0].source, InterpreterSource::Conda);
        assert_eq!(found[0].env_name.as_deref(), Some("ml"));

        // Hatch via pyproject.toml
        let ws_hatch = tmp.path().join("p_hatch");
        std::fs::create_dir_all(&ws_hatch).unwrap();
        std::fs::write(
            ws_hatch.join("pyproject.toml"),
            "[project]\nname = \"My.Proj_x\"\n[tool.hatch.envs.default]\n",
        )
        .unwrap();
        let text = std::fs::read_to_string(ws_hatch.join("pyproject.toml")).unwrap();
        let hatch_env = hatch_env_dir(&ws_hatch, &text, &env).unwrap();
        let hatch_py = make_fake_venv(&hatch_env, "3.12.3");
        // Opening a folder must not start Hatch: it imports the project's
        // own environment collectors.
        let ran = tmp.path().join("hatch-ran");
        make_fake_exec(
            &fake_bin.join("hatch"),
            &format!("#!/bin/sh\ntouch '{}'\n", ran.display()),
        );
        let found = discover_interpreters(&ws_hatch, None, None, &env);
        assert_eq!(found[0].path, hatch_py);
        assert_eq!(found[0].source, InterpreterSource::Hatch);
        assert!(!ran.exists(), "discovery ran hatch");
    }

    /// The folder `hatch env find` (1.18.2) printed for this project.
    #[test]
    fn hatch_env_dir_matches_what_hatch_prints() {
        let env = DiscoveryEnv {
            home: Some(PathBuf::from("/h")),
            hatch_data: Some(PathBuf::from("/d")),
            ..Default::default()
        };
        let dir = |text| hatch_env_dir(Path::new("/tmp/s/h/my.proj"), text, &env).unwrap();
        let named = dir("[project]\nname = \"My.Proj_x\"\n");
        assert!(named.starts_with("/d/env/virtual/my-proj-x"));
        assert!(named.ends_with("my-proj-x"));
        assert_eq!(named.parent().unwrap().file_name().unwrap().len(), 8);
        // With no `[project]` the folder names it.
        assert!(dir("").ends_with("my-proj"));
        #[cfg(not(target_os = "macos"))]
        assert_eq!(
            hatch_env_dir(Path::new("/tmp/s/h/My.Proj"), "", &env).unwrap(),
            Path::new("/d/env/virtual/my-proj/V7Yco6Ex/my-proj")
        );
    }

    /// Poetry imports plugins from the project's `.poetry/plugins` unless told
    /// not to, which would run a repository's code as it is opened.
    #[cfg(unix)]
    #[test]
    fn poetry_discovery_loads_no_project_plugins() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("ws");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("poetry.lock"), "").unwrap();
        let bin = tmp.path().join("bin");
        let args = tmp.path().join("args");
        make_fake_exec(
            &bin.join("poetry"),
            &format!("#!/bin/sh\necho \"$@\" > '{}'\n", args.display()),
        );
        let env = DiscoveryEnv {
            path: Some(bin.into_os_string()),
            ..Default::default()
        };
        discover_interpreters(&root, None, None, &env);
        assert_eq!(
            std::fs::read_to_string(&args).unwrap(),
            "--no-plugins env info -p\n"
        );

        // Nor is it asked where it would start a Python the project brought.
        for name in [".venv", "poetry.toml"] {
            std::fs::remove_file(&args).ok();
            std::fs::write(root.join(name), "").unwrap();
            discover_interpreters(&root, None, None, &env);
            assert!(!args.exists(), "{name}");
            std::fs::remove_file(root.join(name)).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn saved_choice_overrides_in_tree_venv_in_discovery_and_resolution() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("ws");
        let in_tree_py = make_fake_venv(&ws.join(".venv"), "3.10.0");
        let external_py = make_fake_venv(&tmp.path().join("oenv"), "3.11.9");

        let env = DiscoveryEnv {
            path: None,
            home: Some(tmp.path().to_path_buf()),
            ..Default::default()
        };
        let found = discover_interpreters(&ws, Some(&external_py), None, &env);
        assert_eq!(found[0].path, external_py);
        assert_eq!(found[0].source, InterpreterSource::SavedWorkspace);
        assert!(found.iter().any(|i| i.path == in_tree_py));

        // Registry resolution also puts the explicit choice ahead of in-tree .venv.
        set_workspace_explicit(&ws, Some(external_py.clone()));
        assert_eq!(
            resolve_python_for(&ws, &ws, None),
            Some(external_py.clone())
        );
        let lsp = lsp_env_for_root(&ws).expect("lsp env for selected interpreter");
        assert_eq!(lsp.virtual_env, Some(tmp.path().join("oenv")));
        clear_workspace(&ws);
        assert_eq!(resolve_python_for(&ws, &ws, None), Some(in_tree_py));
    }

    #[cfg(unix)]
    #[test]
    fn discovery_keeps_distinct_symlinked_envs_and_never_executes_their_python() {
        use std::os::unix::fs::symlink;
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let base = root.join("python3.12");
        let marker = root.join("unexpected");
        make_fake_exec(&base, &format!("#!/bin/sh\n: > '{}'\n", marker.display()));
        for dir in [".venv", "venv"] {
            let bin = root.join(dir).join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            symlink(&base, bin.join("python")).unwrap();
        }
        let tools = root.join("bin");
        make_fake_exec(
            &tools.join("poetry"),
            &format!("#!/bin/sh\n: > '{}'\n", marker.display()),
        );
        std::fs::write(root.join("poetry.lock"), "").unwrap();
        let env = DiscoveryEnv {
            path: Some(tools.into_os_string()),
            ..Default::default()
        };
        let found = discover_interpreters(root, None, None, &env);
        assert_eq!(found[0].path, root.join(".venv/bin/python"));
        assert_eq!(found[1].path, root.join("venv/bin/python"));
        assert_eq!(found[1].version.as_deref(), Some("3.12"));
        assert!(!marker.exists());
    }

    #[test]
    fn saved_interpreter_store_round_trips_and_clears() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("python_interpreters.json");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let py = PathBuf::from("/tmp/oenv/bin/python");

        save_workspace_interpreter(&store, &ws, Some(&py)).unwrap();
        assert_eq!(saved_interpreter_for(&store, &ws), Some(py));

        save_workspace_interpreter(&store, &ws, None).unwrap();
        assert_eq!(saved_interpreter_for(&store, &ws), None);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&store).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // One choice too many is refused, and the others stay readable.
        let huge = Path::new("/").join("x".repeat(LIMIT));
        save_workspace_interpreter(&store, &ws, Some(&huge)).unwrap_err();
        assert_eq!(saved_interpreter_for(&store, &ws), None);
        save_workspace_interpreter(&store, &ws, None).unwrap();
        std::fs::write(&store, "{bad").unwrap();
        assert!(save_workspace_interpreter(&store, &ws, None).is_err());
        assert_eq!(std::fs::read_to_string(&store).unwrap(), "{bad");
    }
}
