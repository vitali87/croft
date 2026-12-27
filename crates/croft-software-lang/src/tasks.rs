//! Auto-detected project tasks.
//!
//! Croft deliberately has no tasks.json requirement of its own: the repo
//! already declares its rituals in the manifests it ships anyway. This
//! module reads them and turns each into a runnable shell command for the
//! "Tasks: Run Task" picker and the `Cmd+Shift+B` default build:
//!
//! - `.vscode/tasks.json` (JSONC) with platform overrides, editor variables,
//!   input prompts and prerequisite tasks
//! - `Makefile` / `makefile` / `GNUmakefile` targets → `make <target>`
//! - `justfile` / `Justfile` recipes → `just <recipe>`
//! - `package.json` scripts → `npm|pnpm|yarn|bun run <script>` (runner
//!   picked from the lockfile present)
//! - `Cargo.toml` → the standard cargo verbs
//! - `pyproject.toml` `[project.scripts]` → `uv run <name>` (plus
//!   `uv run pytest` when the file mentions pytest)
//! - `tsconfig*.json` → `tsc -p <file>` (`tsc -b <file>` when it has
//!   project references), labelled `tsc: build - <file>` as VS Code
//!   labels it
//!
//! The command line is written to a shell pane's PTY, so PATH, aliases,
//! and env resolve exactly as if the user typed it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// One runnable task. `label` names it in the picker, `command` is the
/// line written to the pane, `source` says which manifest declared it,
/// and `is_build` marks candidates for the `Cmd+Shift+B` default build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Task {
    pub label: String,
    pub command: String,
    pub source: String,
    pub is_build: bool,
    /// tasks.json `group.isDefault` — the one task VS Code's Run Build
    /// Task executes when several carry the build group. Always false for
    /// convention-derived sources (Makefile, Cargo, …).
    pub is_default: bool,
    /// tasks.json `problemMatcher`, kept raw ("$name" string, object, or
    /// array); `problem_matchers::from_tasks_json` translates it when the
    /// task runs (#252). Always None for convention-derived sources.
    pub problem_matcher: Option<serde_json::Value>,
    /// tasks.json `isBackground`: a watcher (`tsc --watch`) that keeps
    /// running, so a launch waiting on it waits for its first build rather
    /// than its exit (#1541). Always false for convention-derived sources.
    pub is_background: bool,
    /// A tasks.json entry's parts, kept apart so `${...}` variables are
    /// expanded and arguments quoted when the task runs; `command` is only
    /// its display line then. None for convention-derived sources.
    pub vscode: Option<VscodeCommand>,
    /// Croft's own pytest task for a `pyproject.toml`: a script of the
    /// project can have the same label.
    pub runs_pytest: bool,
}

/// How a tasks.json entry's `dependsOn` tasks run (#967).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DependsOrder {
    /// Run dependencies in declaration order, stopping on the first failure.
    #[default]
    Sequence,
    /// Run dependencies concurrently and wait for every one to succeed.
    Parallel,
}

/// One node in a resolved `dependsOn` execution plan (#967).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskPlanNode {
    pub task: Task,
    /// Indices into the plan vector that must finish with exit 0 before this
    /// node starts.
    pub deps: Vec<usize>,
}

/// The runnable parts of a tasks.json entry (see [`Task::command_line`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VscodeCommand {
    pub command: String,
    /// How a `{ "value", "quoting" }` command is quoted (#1441); None for a
    /// plain string, whose text keeps its shell meaning.
    pub command_quoting: Option<Quoting>,
    pub args: Vec<TaskArg>,
    /// `options.cwd`.
    pub cwd: Option<String>,
    /// `options.env`, in file order.
    pub env: Vec<(String, String)>,
    /// Why croft can't run this entry (a provider `type` it doesn't know). The
    /// task is still listed, so its build-default slot is never handed to
    /// another task (#1185).
    pub unrunnable: Option<String>,
    /// tasks.json's `inputs` (#1424): what a `${input:id}` asks for.
    pub inputs: Vec<crate::dap::configs::LaunchInput>,
    /// The answers given for this run, by input id.
    pub answers: std::collections::BTreeMap<String, String>,
    /// `dependsOn` task labels, in file order (#967).
    pub depends_on: Vec<String>,
    /// `dependsOrder`: `"sequence"` (default) or `"parallel"` (#967).
    pub depends_order: DependsOrder,
    /// True for a `dependsOn`-only compound task that has no shell command of
    /// its own (#967): running it executes its dependencies and finishes.
    pub compound_only: bool,
}

/// One tasks.json argument: a plain string, or VS Code's
/// `{ "value": …, "quoting": … }` (`ShellQuotedString`, #1441).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskArg {
    pub value: String,
    pub quoting: Option<Quoting>,
}

/// VS Code's `ShellQuoting` for a `{ "value", "quoting" }` word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quoting {
    /// Each character the shell would read as syntax gets a backslash.
    Escape,
    /// Single quotes: nothing inside is expanded.
    Strong,
    /// Double quotes: `$VAR` still expands.
    Weak,
}

impl Quoting {
    /// The `quoting` of a tasks.json word; VS Code quotes strongly when it
    /// is left out.
    fn parse(v: Option<&serde_json::Value>) -> Quoting {
        match v.and_then(|q| q.as_str()) {
            Some("escape") => Quoting::Escape,
            Some("weak") => Quoting::Weak,
            _ => Quoting::Strong,
        }
    }

    /// `value` as one shell word, quoted this way.
    fn apply(self, value: &str) -> String {
        match self {
            Quoting::Strong => quote_word(value),
            Quoting::Weak => format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\"")),
            // A backslash before a newline joins lines instead of keeping
            // the newline, so such a value is quoted strongly instead.
            Quoting::Escape if value.is_empty() || value.contains('\n') => quote_word(value),
            Quoting::Escape => value
                .chars()
                .flat_map(|c| {
                    let plain =
                        c.is_ascii_alphanumeric() || "/._-+=:,@%".contains(c) || !c.is_ascii();
                    (!plain)
                        .then_some('\\')
                        .into_iter()
                        .chain(std::iter::once(c))
                })
                .collect(),
        }
    }
}

impl TaskArg {
    /// A tasks.json word: a string, or an object with a string `value`.
    fn parse(v: &serde_json::Value) -> Option<TaskArg> {
        match v {
            serde_json::Value::String(s) => Some(TaskArg {
                value: s.clone(),
                quoting: None,
            }),
            serde_json::Value::Object(o) => Some(TaskArg {
                value: o.get("value")?.as_str()?.to_string(),
                quoting: Some(Quoting::parse(o.get("quoting"))),
            }),
            _ => None,
        }
    }

    /// The word as the picker shows it.
    fn shown(&self) -> String {
        match self.quoting {
            Some(q) => q.apply(&self.value),
            None => self.value.clone(),
        }
    }
}

impl Task {
    /// The labels this task declares in `dependsOn`, in file order (#967).
    pub fn depends_on(&self) -> &[String] {
        self.vscode
            .as_ref()
            .map(|v| v.depends_on.as_slice())
            .unwrap_or(&[])
    }

    /// How this task's `dependsOn` dependencies run (#967).
    pub fn depends_order(&self) -> DependsOrder {
        self.vscode
            .as_ref()
            .map(|v| v.depends_order)
            .unwrap_or_default()
    }

    /// True when this task is a `dependsOn`-only compound with no shell
    /// command of its own (#967).
    pub fn is_compound_only(&self) -> bool {
        self.vscode.as_ref().is_some_and(|v| v.compound_only)
    }

    /// The distinct `${input:id}` ids this task's command, arguments,
    /// `cwd` and `env` use, in order (#1424).
    pub fn input_refs(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(v) = &self.vscode {
            let texts = std::iter::once(&v.command)
                .chain(v.args.iter().map(|a| &a.value))
                .chain(&v.cwd)
                .chain(v.env.iter().map(|(_, value)| value));
            for text in texts {
                crate::dap::configs::text_input_refs(text, &mut out);
            }
        }
        out
    }

    /// The working directory this task runs in (`options.cwd` expanded against
    /// `ctx`, resolved relative to `ctx.workspace_folder` when relative, or
    /// `ctx.workspace_folder` itself when omitted) (#1065). `None` when croft
    /// cannot know it: the `cd` hands a variable croft does not expand
    /// (`${HOME}`) to the shell, which may put the task anywhere. A known one
    /// is the very folder [`Self::command_line`] `cd`s into.
    pub fn resolved_cwd(&self, ctx: &crate::dap::configs::SubstCtx) -> Option<PathBuf> {
        let Some(v) = &self.vscode else {
            return Some(ctx.workspace_folder.clone());
        };
        let Some(raw_cwd) = &v.cwd else {
            return Some(ctx.workspace_folder.clone());
        };
        let mut answered;
        let ctx = if v.answers.is_empty() {
            ctx
        } else {
            answered = ctx.clone();
            answered
                .inputs
                .extend(v.answers.iter().map(|(k, a)| (k.clone(), a.clone())));
            &answered
        };
        known_cwd(raw_cwd, ctx)
    }

    /// The line to type into the task's shell. A tasks.json entry gets its
    /// `${workspaceFolder}` / `${file}` variables expanded (the shell would
    /// otherwise expand them to nothing and run `/scripts/build.sh`), each
    /// argument with whitespace kept one word (`"fix bug"`), and
    /// `options.cwd` / `options.env` applied in a subshell, so the pane's
    /// own directory and environment are left alone. Err when a required
    /// variable is missing or unsupported (#967).
    pub fn command_line(&self, ctx: &crate::dap::configs::SubstCtx) -> Result<String, String> {
        let Some(v) = &self.vscode else {
            return Ok(self.command.clone());
        };
        if let Some(why) = &v.unrunnable {
            return Err(why.clone());
        }
        if v.compound_only {
            return Ok(String::new());
        }
        let mut answered;
        let ctx = if v.answers.is_empty() {
            ctx
        } else {
            answered = ctx.clone();
            answered
                .inputs
                .extend(v.answers.iter().map(|(k, a)| (k.clone(), a.clone())));
            &answered
        };
        // The command's literal text keeps its shell meaning (`&&`, globs);
        // an argument's is quoted only when it must stay one word.
        let mut line = match v.command_quoting {
            Some(q) => q.apply(&expand_task_value(&v.command, ctx)?),
            None => expand_task_text(&v.command, ctx, false)?,
        };
        for TaskArg {
            value: raw,
            quoting,
        } in &v.args
        {
            if let Some(q) = quoting {
                line.push(' ');
                line.push_str(&q.apply(&expand_task_value(raw, ctx)?));
                continue;
            }
            let literal_space =
                raw.is_empty() || literal_parts(raw).any(|l| l.contains(char::is_whitespace));
            line.push(' ');
            // An argument that expands to nothing (an unset `${env:X}`) is
            // still an argument: left out, the next one took its place
            // (`--name  f` passed `f` as the name).
            let arg = expand_task_text(raw, ctx, literal_space)?;
            line.push_str(if arg.is_empty() { "''" } else { &arg });
        }
        let mut setup = Vec::new();
        if let Some(cwd) = &v.cwd {
            // A folder croft knows goes in as the absolute path `${cwd}`
            // names too (#1065): a relative `cd sub` searches the shell's
            // CDPATH and can land in another `sub`. Only one croft cannot
            // work out is left for the shell to expand.
            let dir = match known_cwd(cwd, ctx) {
                Some(dir) => quote_word(&dir.to_string_lossy()),
                None => expand_task_text(cwd, ctx, true)?,
            };
            setup.push(format!("cd {dir}"));
        }
        for (key, value) in &v.env {
            setup.push(format!(
                "export {key}={}",
                expand_task_text(value, ctx, true)?
            ));
        }
        if setup.is_empty() {
            return Ok(line);
        }
        Ok(format!("({} && {line})", setup.join(" && ")))
    }
}

/// Keep existing shell environment expressions such as `${HOME}` and
/// `${CC:-gcc}`. VS Code's mixed-case placeholders must resolve or fail.
fn is_posix_shell_var(var: &str) -> bool {
    let name_end = var
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(var.len());
    let name = &var[..name_end];
    if name.is_empty()
        || name.starts_with(|c: char| c.is_ascii_digit())
        || !name.chars().any(|c| c.is_ascii_uppercase())
        || !name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
    {
        return false;
    }
    let tail = &var[name_end..];
    tail.is_empty()
        || tail.starts_with(":-")
        || tail.starts_with(":=")
        || tail.starts_with(":?")
        || tail.starts_with(":+")
        || tail.starts_with('-')
        || tail.starts_with('=')
        || tail.starts_with('?')
        || tail.starts_with('+')
        || tail.starts_with('#')
        || tail.starts_with('%')
}

/// An unset `${env:X}` is empty. An explicit shell parameter, on
/// the other hand, must reach the shell literally.
enum TaskVar {
    Value(String),
    Empty,
    KeepShell,
}

fn resolve_task_var(var: &str, ctx: &crate::dap::configs::SubstCtx) -> Result<TaskVar, String> {
    let whole = format!("${{{var}}}");
    match crate::dap::configs::substitute(&whole, ctx) {
        // The PTY's line editor interprets control characters as keystrokes
        // before the shell sees its quoting. Never type those from a selection.
        Ok(value) if var == "selectedText" && value.contains(char::is_control) => Err(
            String::from("${selectedText}: select a single line without control characters"),
        ),
        Ok(value) => Ok(TaskVar::Value(value)),
        Err(_) if var.starts_with("command:") => {
            Err(format!("${{{var}}}: croft cannot run commands in tasks"))
        }
        Err(_) if var.starts_with("config:") => Err(format!(
            "${{{var}}}: croft does not support VS Code config variables in tasks"
        )),
        Err(_) if var.starts_with("env:") => Ok(TaskVar::Empty),
        Err(_) if is_posix_shell_var(var) => Ok(TaskVar::KeepShell),
        Err(e) => Err(e),
    }
}

/// `raw` with its `${...}` variables substituted for a shell line. A value
/// a variable filled in is data whatever it holds, so it is quoted when it
/// needs to be: a workspace `it's` or a file `a;touch x.rs` from a cloned
/// repo must not reach the shell as syntax, in `python3 ${file}` as much as
/// in an argument. Uppercase POSIX shell variables (`${HOME}`) are left bare
/// for the shell; an unset `${env:X}` is empty, as in VS Code; unsupported
/// VS Code variables (`${config:...}`, `${command:...}`, `${execPath}`,
/// `${x}`) refuse the task loudly instead of becoming empty strings in bash
/// (#967).
/// With `quote_literals`, the literal text is quoted too, so the whole
/// result is one shell word.
fn expand_task_text(
    raw: &str,
    ctx: &crate::dap::configs::SubstCtx,
    quote_literals: bool,
) -> Result<String, String> {
    let literal = |out: &mut String, text: &str| {
        if quote_literals && !text.is_empty() {
            out.push_str(&quote_word(text));
        } else {
            out.push_str(text);
        }
    };
    let mut out = String::new();
    let mut rest = raw;
    while let Some(start) = rest.find("${") {
        let Some(len) = rest[start + 2..].find('}') else {
            break;
        };
        literal(&mut out, &rest[..start]);
        let var = &rest[start + 2..start + 2 + len];
        match resolve_task_var(var, ctx)? {
            TaskVar::Value(value)
                if needs_quote(&value) || (quote_literals && value.is_empty()) =>
            {
                out.push_str(&quote_word(&value));
            }
            TaskVar::Value(value) => out.push_str(&value),
            TaskVar::Empty => {}
            TaskVar::KeepShell => {
                out.push_str("${");
                out.push_str(var);
                out.push('}');
            }
        }
        rest = &rest[start + 2 + len + 1..];
    }
    literal(&mut out, rest);
    if quote_literals && out.is_empty() {
        out.push_str("''");
    }
    Ok(out)
}

/// `raw` with its `${...}` variables substituted and nothing quoted, for a
/// word its `quoting` then quotes whole (#1441). Refuses the same variables
/// [`expand_task_text`] refuses.
fn expand_task_value(raw: &str, ctx: &crate::dap::configs::SubstCtx) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = raw;
    while let Some(start) = rest.find("${") {
        let Some(len) = rest[start + 2..].find('}') else {
            break;
        };
        out.push_str(&rest[..start]);
        let var = &rest[start + 2..start + 2 + len];
        match resolve_task_var(var, ctx)? {
            TaskVar::Value(value) => out.push_str(&value),
            TaskVar::Empty => {}
            TaskVar::KeepShell => {
                out.push_str("${");
                out.push_str(var);
                out.push('}');
            }
        }
        rest = &rest[start + 2 + len + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// The folder a task's `options.cwd` names, when croft can work it out
/// (#1065): `raw` expanded against `ctx`, joined to the workspace folder
/// when relative, as an absolute path with its `.` and `..` folded the way a
/// shell's `cd` folds them. The task `cd`s into exactly this path, so it is
/// where the task runs, whatever CDPATH or symlinks say. `None` when the
/// shell would have to expand a variable croft does not know (`${HOME}`),
/// or `raw` uses one croft refuses to run without.
fn known_cwd(raw: &str, ctx: &crate::dap::configs::SubstCtx) -> Option<PathBuf> {
    let expanded = expand_task_value(raw, ctx).ok()?;
    if expanded.contains("${") {
        return None;
    }
    let joined = ctx.workspace_folder.join(&expanded);
    if !joined.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for comp in joined.components() {
        match comp {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    Some(out)
}

/// The literal text of `raw` between its `${...}` variables.
fn literal_parts(raw: &str) -> impl Iterator<Item = &str> {
    let mut rest = Some(raw);
    std::iter::from_fn(move || {
        let r = rest?;
        match r
            .find("${")
            .and_then(|s| r[s + 2..].find('}').map(|l| (s, l)))
        {
            Some((s, l)) => {
                rest = Some(&r[s + 2 + l + 1..]);
                Some(&r[..s])
            }
            None => {
                rest = None;
                Some(r)
            }
        }
    })
}

/// Whether `s` holds anything a shell would read as more than plain text.
fn needs_quote(s: &str) -> bool {
    !s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+=:,@%".contains(c))
}

/// `s` as one single-quoted POSIX shell word.
fn quote_word(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Every task the workspace's manifests declare, in source priority
/// order (tasks.json first so an explicit VS Code default-build wins).
/// A repeated (label, command line) pair is dropped, first source wins.
pub fn discover_tasks(root: &Path) -> Vec<Task> {
    let mut out = Vec::new();
    out.extend(vscode_tasks(root));
    out.extend(makefile_tasks(root));
    out.extend(justfile_tasks(root));
    out.extend(package_json_tasks(root));
    out.extend(cargo_tasks(root));
    out.extend(pyproject_tasks(root));
    out.extend(go_tasks(root));
    out.extend(cmake_tasks(root));
    out.extend(tsconfig_tasks(root));
    dedup(out)
}

/// The task a launch.json `preLaunchTask` / `postDebugTask` names (#1412).
/// The label as written wins; failing that, the label VS Code gives the
/// same auto-detected task: `npm: <script>` for a package.json script
/// (whatever runner croft uses for it, as VS Code labels pnpm, yarn and
/// bun scripts `npm:` too). Err carries a near match to suggest, if any.
pub fn find_task(tasks: Vec<Task>, label: &str) -> Result<Task, Option<String>> {
    if let Some(task) = matching_task(&tasks, label) {
        return Ok(task.clone());
    }
    // The last word is the script or target name in every label croft
    // and VS Code give (`npm: build`, `npm run build`, `make build`).
    let last = |l: &str| l.rsplit([' ', ':']).next().unwrap_or("").to_lowercase();
    let want = last(label);
    Err(tasks
        .into_iter()
        .find(|t| !want.is_empty() && last(&t.label) == want)
        .map(|t| t.label))
}

/// Match explicit labels before falling back to a detected npm script.
fn matching_task<'a>(tasks: &'a [Task], label: &str) -> Option<&'a Task> {
    tasks.iter().find(|t| t.label == label).or_else(|| {
        let script = label.strip_prefix("npm: ")?;
        tasks
            .iter()
            .find(|t| t.source == "package.json" && package_script(&t.label) == Some(script))
    })
}

/// Plan every task before creating a pane. Visit children before their
/// parent and reuse a completed node when several tasks depend on it. An
/// explicit traversal stack also handles deeply nested input without
/// recursively consuming the editor thread's stack.
pub fn resolve_execution_plan(root: Task, tasks: &[Task]) -> Result<Vec<TaskPlanNode>, String> {
    struct Visit<'a> {
        task: &'a Task,
        next: usize,
        deps: Vec<usize>,
        // What the whole branch waits for: the preceding siblings in each
        // sequential group it is in, its ancestors' included.
        after: Vec<usize>,
    }
    let mut stack = vec![Visit {
        task: &root,
        next: 0,
        deps: Vec::new(),
        after: Vec::new(),
    }];
    let mut finished = std::collections::HashMap::<&str, usize>::new();
    let mut visiting = BTreeSet::from([root.label.as_str()]);
    let mut plan = Vec::new();
    while let Some(parent) = stack.last_mut() {
        if let Some(label) = parent.task.depends_on().get(parent.next) {
            let child = matching_task(tasks, label)
                .ok_or_else(|| format!("dependsOn task \"{label}\" was not found"))?;
            if let Some(&idx) = finished.get(child.label.as_str()) {
                if !parent.deps.contains(&idx) {
                    parent.deps.push(idx);
                }
                parent.next += 1;
                continue;
            }
            if !visiting.insert(child.label.as_str()) {
                let mut cycle: Vec<&str> = stack
                    .iter()
                    .map(|f| f.task.label.as_str())
                    .skip_while(|name| *name != child.label)
                    .collect();
                cycle.push(&child.label);
                return Err(format!("circular dependsOn ({})", cycle.join(" -> ")));
            }
            // Delay the whole subtree, including the next sibling's own
            // prerequisites, until the previous one has succeeded.
            let mut after = parent.after.clone();
            if parent.task.depends_order() == DependsOrder::Sequence {
                // All of them: one planned earlier for another branch does
                // not wait for the siblings before it.
                after.extend(&parent.deps);
            }
            stack.push(Visit {
                task: child,
                next: 0,
                deps: Vec::new(),
                after,
            });
            continue;
        }
        let mut node = stack.pop().expect("current visit");
        visiting.remove(node.task.label.as_str());
        for before in node.after {
            if !node.deps.contains(&before) {
                node.deps.push(before);
            }
        }
        finished.insert(&node.task.label, plan.len());
        plan.push(TaskPlanNode {
            task: node.task.clone(),
            deps: node.deps,
        });
    }
    Ok(plan)
}

/// Collect all distinct `${input:id}` refs and input definitions across a
/// resolved task execution plan, in execution order (#967).
pub fn plan_input_refs(
    plan: &[TaskPlanNode],
) -> (Vec<String>, Vec<crate::dap::configs::LaunchInput>) {
    let mut refs = Vec::new();
    let mut defs: Vec<crate::dap::configs::LaunchInput> = Vec::new();
    for node in plan {
        for r in node.task.input_refs() {
            if !refs.contains(&r) {
                refs.push(r);
            }
        }
        if let Some(v) = &node.task.vscode {
            for d in &v.inputs {
                if !defs.iter().any(|x| x.id == d.id) {
                    defs.push(d.clone());
                }
            }
        }
    }
    (refs, defs)
}

/// The script a package.json task's label runs.
fn package_script(label: &str) -> Option<&str> {
    ["npm run ", "pnpm run ", "bun run ", "yarn "]
        .iter()
        .find_map(|runner| label.strip_prefix(runner))
}

/// VS Code's auto-detected TypeScript build task (#1412): `tsc: build -
/// <file>` for each `tsconfig*.json` at the root, running `tsc -p <file>`
/// with the project's own compiler when it has one.
fn tsconfig_tasks(root: &Path) -> Vec<Task> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("tsconfig") && n.ends_with(".json"))
        .filter(|n| !n.contains(char::is_whitespace))
        .collect();
    names.sort();
    let tsc = if crate::proc::find::runnable(&root.join("node_modules/.bin/tsc")) {
        "node_modules/.bin/tsc"
    } else {
        "tsc"
    };
    names
        .into_iter()
        .map(|name| {
            // The filename is repository-controlled and the terminal runs
            // this line, so anything beyond plain text goes in as one word.
            let word = if needs_quote(&name) {
                quote_word(&name)
            } else {
                name.clone()
            };
            // A config with project references builds them only in build
            // mode, which is what VS Code's task switches to.
            let mode = if has_references(&root.join(&name)) {
                "-b"
            } else {
                "-p"
            };
            Task {
                label: format!("tsc: build - {name}"),
                command: format!("{tsc} {mode} {word}"),
                source: name,
                is_build: true,
                is_default: false,
                problem_matcher: Some(serde_json::Value::String(String::from("$tsc"))),
                runs_pytest: false,
                is_background: false,
                vscode: None,
            }
        })
        .collect()
}

/// Whether the tsconfig at `path` lists any project `references`.
fn has_references(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| {
            serde_json::from_str::<serde_json::Value>(&crate::jsonc::strip_jsonc(&text)).ok()
        })
        .and_then(|v| v.get("references")?.as_array().map(|a| !a.is_empty()))
        .unwrap_or(false)
}

/// The task `Cmd+Shift+B` runs: the explicit `isDefault` build task when
/// one is declared, else the first build-flagged task in source priority
/// order.
pub fn default_build_task(tasks: &[Task]) -> Option<&Task> {
    tasks
        .iter()
        .find(|t| t.is_build && t.is_default)
        .or_else(|| tasks.iter().find(|t| t.is_build))
}

fn read_first(root: &Path, names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|n| std::fs::read_to_string(root.join(n)).ok())
}

/// The VS Code platform override key for the host OS (`linux`, `osx`, `windows`).
pub(crate) fn current_os_key() -> &'static str {
    if cfg!(target_os = "macos") {
        "osx"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    }
}

/// Merge a VS Code `options` object: `env` merges key by key (override wins),
/// every other key (`cwd`, `shell`) replaces the base value.
fn merge_options_object(
    base: &mut serde_json::Map<String, serde_json::Value>,
    over: &serde_json::Map<String, serde_json::Value>,
) {
    use serde_json::Value;
    for (key, value) in over {
        if let (Some(Value::Object(env)), "env", Value::Object(own_env)) =
            (base.get_mut(key), key.as_str(), value)
        {
            env.extend(own_env.clone());
        } else {
            base.insert(key.clone(), value.clone());
        }
    }
}

/// Merge the OS-specific override object (`linux` / `osx` / `windows`) over
/// `obj`, as VS Code's tasks.json loader does (#967). Top-level and per-task
/// objects both use this merge.
fn apply_os_override(obj: &serde_json::Value, os_key: &str) -> serde_json::Value {
    use serde_json::Value;
    let mut out = obj.clone();
    let Some(map) = out.as_object_mut() else {
        return out;
    };
    let os_block = map.get(os_key).and_then(|v| v.as_object()).cloned();
    if let Some(os_fields) = os_block {
        for (key, value) in os_fields {
            if key == "options"
                && let (Some(Value::Object(base_opts)), Value::Object(over_opts)) =
                    (map.get_mut("options"), &value)
            {
                merge_options_object(base_opts, over_opts);
            } else {
                map.insert(key, value);
            }
        }
    }
    for k in ["linux", "osx", "windows"] {
        map.remove(k);
    }
    out
}

/// Reject invalid entries as a whole. Ignoring even one prerequisite could
/// run a build against stale inputs.
fn dependencies(t: &serde_json::Value) -> Result<(Vec<String>, DependsOrder), String> {
    use serde_json::Value;
    let Some(raw) = t.get("dependsOn") else {
        return Ok((Vec::new(), DependsOrder::Sequence));
    };
    let labels = raw
        .as_array()
        .map_or_else(|| std::slice::from_ref(raw), Vec::as_slice);
    let mut deps = Vec::with_capacity(labels.len());
    for label in labels {
        let Some(name) = label.as_str().filter(|s| !s.trim().is_empty()) else {
            return Err(String::from(
                "dependsOn expects a task label or a list of labels",
            ));
        };
        deps.push(name.to_owned());
    }
    let order = match t.get("dependsOrder") {
        None => DependsOrder::Sequence,
        Some(Value::String(order)) if order == "sequence" => DependsOrder::Sequence,
        Some(Value::String(order)) if order == "parallel" => DependsOrder::Parallel,
        Some(_) => return Err(String::from("dependsOrder must be sequence or parallel")),
    };
    Ok((deps, order))
}

fn vscode_tasks(root: &Path) -> Vec<Task> {
    vscode_tasks_for_os(root, current_os_key())
}

fn vscode_tasks_for_os(root: &Path, os_key: &str) -> Vec<Task> {
    let Some(text) = read_first(root, &[".vscode/tasks.json"]) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&crate::jsonc::strip_jsonc(&text)) else {
        return Vec::new();
    };
    let top = apply_os_override(&v, os_key);
    let Some(tasks) = top.get("tasks").and_then(|t| t.as_array()) else {
        return Vec::new();
    };
    let inputs = crate::dap::configs::parse_inputs(&top);
    tasks
        .iter()
        .map(|t| {
            let with_os = apply_os_override(t, os_key);
            with_top_level(&with_os, &top)
        })
        .filter_map(|t| {
            let t = &t;
            let parsed = dependencies(t);
            let error = parsed.as_ref().err().cloned();
            let (depends_on, depends_order) = parsed.unwrap_or_default();
            let mut entry = provider_command(root, t, &depends_on)?;
            if let Some(reason) = error {
                entry.unrunnable = Some(reason);
            }
            let command = entry.command.as_str();
            let mut args: Vec<TaskArg> = entry.args;
            if !entry.compound_only {
                args.extend(
                    t.get("args")
                        .and_then(|a| a.as_array())
                        .map(|a| a.iter().filter_map(TaskArg::parse).collect::<Vec<_>>())
                        .unwrap_or_default(),
                );
            }
            let options = t.get("options");
            let vscode = VscodeCommand {
                command: command.to_string(),
                command_quoting: entry.command_quoting,
                args: args.clone(),
                cwd: options
                    .and_then(|o| o.get("cwd"))
                    .and_then(|c| c.as_str())
                    .map(str::to_string)
                    .or(entry.cwd),
                unrunnable: entry.unrunnable,
                inputs: inputs.clone(),
                answers: Default::default(),
                depends_on: depends_on.clone(),
                depends_order,
                compound_only: entry.compound_only,
                env: options
                    .and_then(|o| o.get("env"))
                    .and_then(|e| e.as_object())
                    .map(|e| {
                        e.iter()
                            .filter(|(k, _)| {
                                !k.is_empty()
                                    && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                                    && !k.starts_with(|c: char| c.is_ascii_digit())
                            })
                            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                            .collect()
                    })
                    .unwrap_or_default(),
            };
            let mut line = if entry.compound_only {
                format!("dependsOn: {}", depends_on.join(", "))
            } else {
                match entry.command_quoting {
                    Some(q) => q.apply(command),
                    None => command.to_string(),
                }
            };
            for a in &args {
                line.push(' ');
                line.push_str(&a.shown());
            }
            // VS Code labels a label-less entry by its full command line,
            // not the bare program: three label-less `npm` entries must
            // stay three tasks, not collapse to one "npm".
            let label = t
                .get("label")
                .and_then(|l| l.as_str())
                .map(str::to_string)
                .or(entry.label)
                .unwrap_or(line.clone());
            let is_build = match t.get("group") {
                Some(serde_json::Value::String(s)) => s == "build",
                Some(g) => g.get("kind").and_then(|k| k.as_str()) == Some("build"),
                None => false,
            };
            let is_default = t
                .get("group")
                .and_then(|g| g.get("isDefault"))
                .and_then(|d| d.as_bool())
                .unwrap_or(false);
            Some(Task {
                label,
                command: line,
                source: "tasks.json".to_string(),
                is_build,
                is_default,
                problem_matcher: t.get("problemMatcher").cloned(),
                runs_pytest: false,
                is_background: t
                    .get("isBackground")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
                vscode: Some(vscode),
            })
        })
        .collect()
}

/// A tasks.json entry with what it leaves out taken from the file's top
/// level, as VS Code does (#1441): the top-level `options` sit under the
/// task's own (its `cwd` wins, and the `env` maps merge key by key with the
/// task's values winning), and a task with no `command` of its own runs the
/// top-level `command` and its `args`, followed by any of its own. A `type` it
/// leaves out is the top level's too. A `dependsOn` task with no command
/// stays a compound task.
fn with_top_level(t: &serde_json::Value, top: &serde_json::Value) -> serde_json::Value {
    use serde_json::Value;
    let mut t = t.clone();
    let Some(task) = t.as_object_mut() else {
        return t;
    };
    if let Some(kind) = top.get("type")
        && !task.contains_key("type")
    {
        task.insert("type".into(), kind.clone());
    }
    if !task.contains_key("command")
        && !task.contains_key("dependsOn")
        && let Some(command) = top.get("command")
    {
        task.insert("command".into(), command.clone());
        // The task's own `args` are extra arguments to the shared command,
        // after the top-level ones, as VS Code's `fillGlobals` joins them.
        if let Some(Value::Array(shared)) = top.get("args") {
            let mut args = shared.clone();
            if let Some(Value::Array(own)) = task.get("args") {
                args.extend(own.iter().cloned());
            }
            task.insert("args".into(), Value::Array(args));
        }
    }
    if let Some(Value::Object(shared)) = top.get("options") {
        let mut options = shared.clone();
        if let Some(Value::Object(own)) = task.get("options") {
            merge_options_object(&mut options, own);
        }
        task.insert("options".into(), Value::Object(options));
    }
    t
}

/// What a tasks.json entry runs, before its own `args` and `options`.
struct ProviderCommand {
    command: String,
    command_quoting: Option<Quoting>,
    args: Vec<TaskArg>,
    cwd: Option<String>,
    /// VS Code's label for a provider task with none of its own.
    label: Option<String>,
    unrunnable: Option<String>,
    compound_only: bool,
}

/// The command a tasks.json entry runs. One with a `command` runs it. One
/// without is a provider task (`"type": "npm", "script": "compile"` is what
/// VS Code's Configure Default Build Task writes for an npm script) or a
/// `dependsOn`-only compound task: an npm script runs with the runner the
/// repo's lockfile picks, from its `path` package; a `dependsOn`-only entry
/// runs its dependencies in order (#967); anything else is kept as an entry
/// croft refuses to run, so a default build is never swapped for another
/// task (#1185). `None` only for an entry that is not a task.
fn provider_command(
    root: &Path,
    t: &serde_json::Value,
    depends_on: &[String],
) -> Option<ProviderCommand> {
    if let Some(command) = t.get("command").and_then(TaskArg::parse) {
        return Some(ProviderCommand {
            command: command.value,
            command_quoting: command.quoting,
            args: Vec::new(),
            cwd: None,
            label: None,
            unrunnable: None,
            compound_only: false,
        });
    }
    let kind = t.get("type").and_then(|k| k.as_str());
    let path = t
        .get("path")
        .and_then(|p| p.as_str())
        .map(|p| p.trim_end_matches('/'))
        .filter(|p| !p.is_empty());
    if kind == Some("npm")
        && let Some(script) = t.get("script").and_then(|s| s.as_str())
    {
        let runner = js_runner(root);
        return Some(ProviderCommand {
            command: runner.to_string(),
            command_quoting: None,
            args: vec![TaskArg {
                value: script.to_string(),
                quoting: None,
            }],
            cwd: path.map(|p| format!("${{workspaceFolder}}/{p}")),
            label: Some(match path {
                Some(p) => format!("npm: {script} - {p}"),
                None => format!("npm: {script}"),
            }),
            unrunnable: None,
            compound_only: false,
        });
    }
    match kind {
        Some(k) if k != "shell" && k != "process" => Some(ProviderCommand {
            command: String::new(),
            command_quoting: None,
            args: Vec::new(),
            cwd: None,
            label: Some(format!("{k} task")),
            unrunnable: Some(format!("it uses type \"{k}\", which croft cannot run")),
            compound_only: false,
        }),
        _ if !depends_on.is_empty() => Some(ProviderCommand {
            command: String::new(),
            command_quoting: None,
            args: Vec::new(),
            cwd: None,
            label: Some(String::from("compound task")),
            unrunnable: None,
            compound_only: true,
        }),
        _ if t.get("dependsOn").is_some() => Some(ProviderCommand {
            command: String::new(),
            command_quoting: None,
            args: Vec::new(),
            cwd: None,
            label: Some(String::from("compound task")),
            unrunnable: Some(String::from(
                "its dependsOn list is empty and it has no command",
            )),
            compound_only: false,
        }),
        _ => None,
    }
}

/// The package script runner a JS repo uses, by its lockfile.
fn js_runner(root: &Path) -> &'static str {
    if root.join("bun.lockb").exists() || root.join("bun.lock").exists() {
        "bun run"
    } else if root.join("pnpm-lock.yaml").exists() {
        "pnpm run"
    } else if root.join("yarn.lock").exists() {
        "yarn"
    } else {
        "npm run"
    }
}

/// Whether a trimmed Makefile line starts a `define ... endef` block
/// (including optional `override` / `export` / `private` qualifiers), while
/// leaving a target (`define:`) or ordinary assignment (`define = value`,
/// `define += value`) untouched (#1081).
fn opens_make_define(trimmed: &str) -> bool {
    let mut words = trimmed.split_whitespace();
    let mut word = words.next();
    while matches!(word, Some("override" | "export" | "private")) {
        word = words.next();
    }
    if word != Some("define") {
        return false;
    }
    let Some(name) = words.next() else {
        return false;
    };
    !name.starts_with([':', '='])
        && !name.starts_with("+=")
        && !name.starts_with("?=")
        && !name.starts_with("!=")
}

/// Whether a trimmed line inside a `define ... endef` body opens a nested
/// `define` block (#1081). Inside a `define` body GNU Make only recognizes a
/// bare `define` directive (not `export define` / `override define` /
/// `private define`, which are literal variable text).
fn opens_nested_make_define(trimmed: &str) -> bool {
    trimmed == "define"
        || trimmed
            .strip_prefix("define")
            .is_some_and(|rest| rest.starts_with([' ', '\t']))
}

/// Whether `line` ends with an odd number of trailing backslashes (a GNU Make
/// line continuation rather than an escaped literal backslash).
fn has_odd_trailing_backslashes(line: &str) -> bool {
    line.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
}

/// Whether a trimmed Makefile line closes a `define ... endef` block (#1081).
fn closes_make_define(trimmed: &str) -> bool {
    trimmed == "endef"
        || trimmed
            .strip_prefix("endef")
            .is_some_and(|rest| rest.starts_with([' ', '\t', '#']))
}

/// Whether a justfile attribute line (`[private]`, `[group('ci'), private]`)
/// carries the `private` attribute outside quoted arguments (#1081).
fn just_attr_has_private(trimmed: &str) -> bool {
    let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return false;
    };
    let mut quote: Option<char> = None;
    let mut escape = false;
    let mut start = 0;
    for (i, ch) in inner.char_indices() {
        if let Some(q) = quote {
            if escape {
                escape = false;
            } else if ch == '\\' && q == '"' {
                escape = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            ',' => {
                if inner[start..i].trim() == "private" {
                    return true;
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    inner[start..].trim() == "private"
}

fn makefile_tasks(root: &Path) -> Vec<Task> {
    let Some(text) = read_first(root, &["Makefile", "makefile", "GNUmakefile"]) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    let mut define_depth: usize = 0;
    let mut lines = text.lines();
    while let Some(raw_line) = lines.next() {
        // In GNU Make a tab-prefixed line is literal recipe/body text, never
        // a `define` / `endef` directive (leading spaces are still allowed).
        if define_depth > 0 {
            if !raw_line.starts_with('\t') {
                let trimmed = raw_line.trim_start();
                if opens_nested_make_define(trimmed) {
                    define_depth += 1;
                } else if closes_make_define(trimmed) {
                    define_depth -= 1;
                }
            }
            // GNU Make reads a `define` body by logical lines too: a physical
            // line after a backslash continuation is still part of the line
            // above, never a `define` / `endef` directive of its own.
            if has_odd_trailing_backslashes(raw_line) {
                for cont in lines.by_ref() {
                    if !has_odd_trailing_backslashes(cont) {
                        break;
                    }
                }
            }
            continue;
        }
        // Join top-level backslash-continued lines into one logical line so a
        // continued assignment or recipe whose next physical line starts with
        // `define` is never misread as opening a `define ... endef` block.
        let logical: std::borrow::Cow<'_, str> = if has_odd_trailing_backslashes(raw_line) {
            let mut joined = raw_line[..raw_line.len() - 1].to_string();
            for cont in lines.by_ref() {
                joined.push(' ');
                if has_odd_trailing_backslashes(cont) {
                    joined.push_str(&cont[..cont.len() - 1]);
                } else {
                    joined.push_str(cont);
                    break;
                }
            }
            std::borrow::Cow::Owned(joined)
        } else {
            std::borrow::Cow::Borrowed(raw_line)
        };
        let line: &str = &logical;
        let trimmed = (!line.starts_with('\t')).then(|| line.trim_start());
        if trimmed.is_some_and(opens_make_define) {
            define_depth = 1;
            continue;
        }
        // Recipe lines are tab-indented; rules start at column zero.
        if line.starts_with(['\t', ' ', '#']) {
            continue;
        }
        // `target: deps` (and double-colon `target:: deps` / grouped `a b &:`)
        // — skip assignments (`=`, `:=`, `::=`, `:::=`), computed heads
        // (`$(addprefix ...)`), pattern rules (`%.o:`), special targets
        // (`.PHONY:`), and multi-token directives (`vpath %.c a:b`, `include`).
        let Some((head, rest)) = line.split_once(':') else {
            continue;
        };
        if rest.starts_with('=')
            || rest.starts_with(":=")
            || rest.starts_with("::=")
            || head.contains(['=', '#', '$', '(', ')'])
        {
            continue;
        }
        let head = head.trim_end();
        let head = head.strip_suffix('&').unwrap_or(head).trim_end();
        let mut head_words = head.split_whitespace();
        if matches!(
            head_words.next(),
            Some(
                "ifeq"
                    | "ifneq"
                    | "ifdef"
                    | "ifndef"
                    | "include"
                    | "-include"
                    | "sinclude"
                    | "vpath"
                    | "undefine"
            )
        ) && head_words.next().is_some()
        {
            continue;
        }
        for name in head.split_whitespace() {
            if name.is_empty()
                || name.starts_with('.')
                || name.contains(['%', '$', '=', ';', '(', ')', '"', '\''])
                || !seen.insert(name.to_string())
            {
                continue;
            }
            out.push(Task {
                label: format!("make {name}"),
                command: format!("make {name}"),
                source: "Makefile".to_string(),
                is_build: name == "build" || name == "all",
                is_default: false,
                problem_matcher: None,
                runs_pytest: false,
                is_background: false,
                vscode: None,
            });
        }
    }
    out
}

fn justfile_tasks(root: &Path) -> Vec<Task> {
    let Some(text) = read_first(root, &["justfile", "Justfile", ".justfile"]) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut pending_private = false;
    for line in text.lines() {
        if line.starts_with([' ', '\t', '#']) {
            continue;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if just_attr_has_private(trimmed) {
                pending_private = true;
            }
            continue;
        }
        let is_private = std::mem::take(&mut pending_private);
        if line.starts_with("set ") {
            continue;
        }
        // `recipe arg="x":` and quiet `@recipe:` — the name is the first word;
        // assignments (`name := value`) carry `:=` and are skipped.
        let Some((head, rest)) = line.split_once(':') else {
            continue;
        };
        if rest.starts_with('=') {
            continue;
        }
        let raw_name = head.split_whitespace().next().unwrap_or("");
        let name = raw_name.strip_prefix('@').unwrap_or(raw_name);
        if is_private
            || name.is_empty()
            || name.starts_with('_')
            || !name
                .chars()
                .all(|c| c.is_alphanumeric() || "_-".contains(c))
        {
            continue;
        }
        out.push(Task {
            label: format!("just {name}"),
            command: format!("just {name}"),
            source: "justfile".to_string(),
            is_build: name == "build",
            is_default: false,
            problem_matcher: None,
            runs_pytest: false,
            is_background: false,
            vscode: None,
        });
    }
    out
}

fn package_json_tasks(root: &Path) -> Vec<Task> {
    let Some(text) = read_first(root, &["package.json"]) else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    // Pick the runner the repo actually uses, by its lockfile.
    let runner = js_runner(root);
    let mut out: Vec<Task> = v
        .get("scripts")
        .and_then(|s| s.as_object())
        .into_iter()
        .flat_map(|scripts| scripts.keys())
        .map(|name| Task {
            label: format!("{runner} {name}"),
            command: format!("{runner} {name}"),
            source: "package.json".to_string(),
            is_build: name == "build",
            is_default: false,
            problem_matcher: None,
            runs_pytest: false,
            is_background: false,
            vscode: None,
        })
        .collect();
    // A workspaces monorepo keeps most scripts in its packages (#1515).
    // Each runs from its own folder with the root lockfile's runner, under
    // the label VS Code's npm task detection gives it, which is also what a
    // launch.json `preLaunchTask` names. None is a build default: with
    // several packages, picking one's `build` for Run Build Task would be
    // a guess.
    for rel in workspace_packages(root, &v) {
        let Ok(text) = std::fs::read_to_string(root.join(&rel).join("package.json")) else {
            continue;
        };
        let Ok(pkg) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let Some(scripts) = pkg.get("scripts").and_then(|s| s.as_object()) else {
            continue;
        };
        for name in scripts.keys() {
            out.push(Task {
                label: format!("npm: {name} - {rel}"),
                command: format!("{runner} {name}"),
                source: format!("{rel}/package.json"),
                is_build: false,
                is_default: false,
                problem_matcher: None,
                runs_pytest: false,
                is_background: false,
                vscode: Some(VscodeCommand {
                    command: runner.to_string(),
                    command_quoting: None,
                    // A script name can hold shell syntax (`check;false`);
                    // it goes to the runner as one word.
                    args: vec![TaskArg {
                        value: name.clone(),
                        quoting: needs_quote(name).then_some(Quoting::Strong),
                    }],
                    cwd: Some(format!("${{workspaceFolder}}/{rel}")),
                    env: Vec::new(),
                    unrunnable: None,
                    // package.json scripts have no `${input:id}` prompts.
                    inputs: Vec::new(),
                    answers: Default::default(),
                    depends_on: Vec::new(),
                    depends_order: DependsOrder::Sequence,
                    compound_only: false,
                }),
            });
        }
    }
    out
}

/// Deepest folder level a workspace glob is followed to: `packages/*` is
/// two, a `**` pattern stops here, so a stray glob cannot walk the disk.
const WORKSPACE_GLOB_DEPTH: usize = 4;

/// The member packages of a JS workspaces monorepo at `root`, as sorted
/// `/`-separated paths relative to it (#1515): `pnpm-workspace.yaml`'s
/// `packages:` list when that file exists (pnpm reads only it), or else the
/// root package.json's `workspaces` globs (an array, or yarn's
/// `{ "packages": [...] }`). A `!` glob excludes.
/// Only folders holding a package.json count, and `node_modules` and
/// dot folders are never entered.
fn workspace_packages(root: &Path, manifest: &serde_json::Value) -> Vec<String> {
    let globs: Vec<String> = match std::fs::read_to_string(root.join("pnpm-workspace.yaml")) {
        Ok(yaml) => pnpm_workspace_globs(&yaml),
        Err(_) => manifest
            .get("workspaces")
            .and_then(|w| {
                w.as_array()
                    .or_else(|| w.get("packages").and_then(|p| p.as_array()))
            })
            .into_iter()
            .flatten()
            .filter_map(|g| g.as_str().map(str::to_string))
            .collect(),
    };
    let build = |neg: bool| {
        let mut b = globset::GlobSetBuilder::new();
        for g in &globs {
            if g.starts_with('!') != neg {
                continue;
            }
            let g = g.trim_start_matches('!').trim_start_matches("./");
            let g = g.trim_end_matches('/');
            if let Ok(glob) = globset::GlobBuilder::new(g).literal_separator(true).build() {
                b.add(glob);
            }
        }
        b.build().ok()
    };
    let (Some(include), Some(exclude)) = (build(false), build(true)) else {
        return Vec::new();
    };
    if include.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut stack = vec![(String::new(), 0usize)];
    while let Some((rel, depth)) = stack.pop() {
        if depth == WORKSPACE_GLOB_DEPTH {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(root.join(&rel)) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == "node_modules" || name.starts_with('.') {
                continue;
            }
            // `file_type` does not follow a symlink: a linked package
            // (pnpm's) is not walked twice.
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let child = if rel.is_empty() {
                name
            } else {
                format!("{rel}/{name}")
            };
            if include.is_match(&child)
                && !exclude.is_match(&child)
                && root.join(&child).join("package.json").is_file()
            {
                found.push(child.clone());
            }
            stack.push((child, depth + 1));
        }
    }
    found.sort();
    found
}

/// The `packages:` globs of a `pnpm-workspace.yaml`, read as the plain
/// block list pnpm documents (`  - 'packages/*'`), without a YAML parser.
fn pnpm_workspace_globs(yaml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in yaml.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if !line.starts_with([' ', '\t', '-']) {
            inside = trimmed == "packages:";
            continue;
        }
        if inside && let Some(item) = trimmed.strip_prefix('-') {
            let item = item.split(" #").next().unwrap_or("").trim();
            let item = item.trim_matches(|c| c == '\'' || c == '"');
            if !item.is_empty() {
                out.push(item.to_string());
            }
        }
    }
    out
}

fn cargo_tasks(root: &Path) -> Vec<Task> {
    if !root.join("Cargo.toml").is_file() {
        return Vec::new();
    }
    [
        ("cargo build", true),
        ("cargo test", false),
        ("cargo clippy", false),
        ("cargo run", false),
    ]
    .into_iter()
    .map(|(cmd, is_build)| Task {
        label: cmd.to_string(),
        command: cmd.to_string(),
        source: "Cargo.toml".to_string(),
        is_build,
        is_default: false,
        problem_matcher: None,
        runs_pytest: false,
        is_background: false,
        vscode: None,
    })
    .collect()
}

/// A convention task: `command` under its own name, with a built-in
/// problem matcher so its errors land in PROBLEMS.
fn convention_task(command: String, source: &str, is_build: bool, matcher: Option<&str>) -> Task {
    Task {
        label: command.clone(),
        command,
        source: source.to_string(),
        is_build,
        is_default: false,
        problem_matcher: matcher.map(serde_json::Value::from),
        runs_pytest: false,
        is_background: false,
        vscode: None,
    }
}

/// Tasks for a Go module (#1361): build, test and vet every package, and
/// `go run .` when the module root is a command. Errors go through the
/// `$go` matcher.
fn go_tasks(root: &Path) -> Vec<Task> {
    if !root.join("go.mod").is_file() {
        return Vec::new();
    }
    let mut out = vec![
        convention_task("go build ./...".into(), "go.mod", true, Some("$go")),
        convention_task("go test ./...".into(), "go.mod", false, Some("$go")),
        convention_task("go vet ./...".into(), "go.mod", false, Some("$go")),
    ];
    if root_is_go_main(root) {
        out.push(convention_task(
            "go run .".into(),
            "go.mod",
            false,
            Some("$go"),
        ));
    }
    out
}

/// Whether the module root holds a `package main` (a test file aside).
/// The package clause is the first token outside comments, and a file
/// marked `//go:build ignore` is not part of the package.
fn root_is_go_main(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        name.ends_with(".go")
            && !name.ends_with("_test.go")
            && std::fs::read_to_string(e.path())
                .is_ok_and(|text| go_package_name(&text).as_deref() == Some("main"))
    })
}

/// The package a Go source file declares, or `None` when it has none or
/// a `//go:build ignore` constraint keeps the Go tool from building it.
fn go_package_name(text: &str) -> Option<String> {
    let mut rest = text;
    loop {
        rest = rest.trim_start();
        if let Some(after) = rest.strip_prefix("//") {
            let (line, tail) = after.split_once('\n').unwrap_or((after, ""));
            if let Some(expr) = line.strip_prefix("go:build")
                && expr
                    .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '!')
                    .any(|w| w == "ignore")
            {
                return None;
            }
            rest = tail;
        } else if let Some(after) = rest.strip_prefix("/*") {
            rest = after.split_once("*/")?.1;
        } else {
            let mut words = rest.split_whitespace();
            return (words.next()? == "package")
                .then(|| words.next())
                .flatten()
                .map(|w| w.trim_end_matches(';').to_string());
        }
    }
}

/// Tasks for a CMake project (#1361): configure, build (the build task)
/// and test. `CMakePresets.json` presets are used when it has them;
/// otherwise the build folder is the one `compile_commands.json` already
/// points into, else `build`. Before the folder is configured, the build
/// task configures it first, so `Cmd+Shift+B` works on a fresh checkout.
/// Compiler errors go through the `$gcc` matcher.
fn cmake_tasks(root: &Path) -> Vec<Task> {
    if !root.join("CMakeLists.txt").is_file() {
        return Vec::new();
    }
    const SOURCE: &str = "CMakeLists.txt";
    let word = |s: &str| {
        if needs_quote(s) {
            quote_word(s)
        } else {
            s.to_string()
        }
    };
    if let Some(presets) = cmake_presets(root) {
        let dir = word(&presets.binary_dir);
        let mut out = vec![convention_task(
            format!("cmake --preset {}", word(&presets.configure)),
            SOURCE,
            false,
            None,
        )];
        let build = match &presets.build {
            Some(b) => format!("cmake --build --preset {}", word(b)),
            None => format!("cmake --build {dir}"),
        };
        let build = if root
            .join(&presets.binary_dir)
            .join("CMakeCache.txt")
            .is_file()
        {
            build
        } else {
            format!("{} && {build}", out[0].command)
        };
        out.push(convention_task(build, SOURCE, true, Some("$gcc")));
        out.push(convention_task(
            match &presets.test {
                Some(t) => format!("ctest --preset {}", word(t)),
                None => format!("ctest --test-dir {dir}"),
            },
            SOURCE,
            false,
            None,
        ));
        return out;
    }
    let dir = cmake_build_dir(root);
    let shell_dir = word(&dir);
    let configure = format!("cmake -S . -B {shell_dir}");
    let build = format!("cmake --build {shell_dir}");
    let build_line = if root.join(&dir).join("CMakeCache.txt").is_file() {
        build
    } else {
        format!("{configure} && {build}")
    };
    vec![
        convention_task(configure, SOURCE, false, None),
        convention_task(build_line, SOURCE, true, Some("$gcc")),
        convention_task(format!("ctest --test-dir {shell_dir}"), SOURCE, false, None),
    ]
}

/// The build folder a CMake project already uses: the one the root's
/// `compile_commands.json` link points into (how clangd is usually shown
/// the build), else `build`.
fn cmake_build_dir(root: &Path) -> String {
    std::fs::read_link(root.join("compile_commands.json"))
        .ok()
        .and_then(|target| {
            let target = if target.is_absolute() {
                target.strip_prefix(root).ok()?.to_path_buf()
            } else {
                target
            };
            let dir = target
                .parent()?
                .to_str()?
                .trim_start_matches("./")
                .to_string();
            (!dir.is_empty() && !dir.split('/').any(|c| c == "..")).then_some(dir)
        })
        .unwrap_or_else(|| String::from("build"))
}

/// What `CMakePresets.json` names: its first enabled configure preset,
/// that preset's build folder, and the first build and test presets made
/// for it.
struct CmakePresets {
    configure: String,
    binary_dir: String,
    build: Option<String>,
    test: Option<String>,
}

fn cmake_presets(root: &Path) -> Option<CmakePresets> {
    let text = std::fs::read_to_string(root.join("CMakePresets.json")).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let all = |kind: &str| -> Vec<serde_json::Value> {
        v.get(kind)
            .and_then(|p| p.as_array())
            .cloned()
            .unwrap_or_default()
    };
    let name = |p: &serde_json::Value| p["name"].as_str().unwrap_or_default().to_string();
    // Presets a user can pick: named, not hidden, and not disabled by
    // their (possibly inherited) condition on this host.
    let visible = |presets: &[serde_json::Value]| -> Vec<serde_json::Value> {
        presets
            .iter()
            .filter(|p| p.get("hidden").and_then(|h| h.as_bool()) != Some(true))
            .filter(|p| p.get("name").and_then(|n| n.as_str()).is_some())
            .filter(|p| {
                preset_field(presets, p, "condition", 0)
                    .is_none_or(|c| cmake_condition_holds(&c, &name(p)))
            })
            .cloned()
            .collect()
    };
    let configures = all("configurePresets");
    let configure = visible(&configures).into_iter().next()?;
    let configure_name = name(&configure);
    let binary_dir = preset_field(&configures, &configure, "binaryDir", 0)
        .and_then(|b| b.as_str().map(str::to_string))
        .map(|b| {
            b.replace("${sourceDir}/", "")
                .replace("${presetName}", &configure_name)
        })
        .filter(|b| !b.contains("${") && !b.is_empty())
        .unwrap_or_else(|| String::from("build"));
    let for_configure = |kind: &str| {
        let presets = all(kind);
        visible(&presets)
            .iter()
            .find(|p| {
                preset_field(&presets, p, "configurePreset", 0)
                    .is_some_and(|c| c.as_str() == Some(&configure_name))
            })
            .map(name)
    };
    Some(CmakePresets {
        build: for_configure("buildPresets"),
        test: for_configure("testPresets"),
        configure: configure_name,
        binary_dir,
    })
}

/// A preset's `key`, its own or the first one its `inherits` chain gives.
fn preset_field(
    presets: &[serde_json::Value],
    preset: &serde_json::Value,
    key: &str,
    depth: usize,
) -> Option<serde_json::Value> {
    if let Some(value) = preset.get(key) {
        return Some(value.clone());
    }
    if depth > 16 {
        return None;
    }
    let parents: Vec<&str> = match preset.get("inherits")? {
        serde_json::Value::String(s) => vec![s.as_str()],
        serde_json::Value::Array(a) => a.iter().filter_map(|p| p.as_str()).collect(),
        _ => Vec::new(),
    };
    parents.into_iter().find_map(|parent| {
        let p = presets
            .iter()
            .find(|p| p.get("name").and_then(|n| n.as_str()) == Some(parent))?;
        preset_field(presets, p, key, depth + 1)
    })
}

/// Whether a preset `condition` holds on this host. A kind this does not
/// know counts as true, so an unfamiliar preset is still offered.
fn cmake_condition_holds(c: &serde_json::Value, preset_name: &str) -> bool {
    let expand = |s: &serde_json::Value| -> String {
        let host = match std::env::consts::OS {
            "linux" => "Linux",
            "macos" => "Darwin",
            "windows" => "Windows",
            other => other,
        };
        let s = s
            .as_str()
            .unwrap_or_default()
            .replace("${hostSystemName}", host)
            .replace("${presetName}", preset_name);
        regex::Regex::new(r"\$p?env\{([^}]*)\}")
            .map(|re| {
                re.replace_all(&s, |m: &regex::Captures| {
                    std::env::var(&m[1]).unwrap_or_default()
                })
                .into_owned()
            })
            .unwrap_or(s)
    };
    let list = |key: &str| -> Vec<String> {
        c.get(key)
            .and_then(|l| l.as_array())
            .map(|a| a.iter().map(expand).collect())
            .unwrap_or_default()
    };
    let conditions = |key: &str| -> Vec<serde_json::Value> {
        c.get(key)
            .and_then(|l| l.as_array())
            .cloned()
            .unwrap_or_default()
    };
    let matches = || {
        regex::Regex::new(&expand(&c["regex"])).is_ok_and(|re| re.is_match(&expand(&c["string"])))
    };
    match c {
        serde_json::Value::Null => return true,
        serde_json::Value::Bool(b) => return *b,
        _ => {}
    }
    match c.get("type").and_then(|t| t.as_str()) {
        Some("const") => c.get("value").and_then(|v| v.as_bool()).unwrap_or(true),
        Some("equals") => expand(&c["lhs"]) == expand(&c["rhs"]),
        Some("notEquals") => expand(&c["lhs"]) != expand(&c["rhs"]),
        Some("inList") => list("list").contains(&expand(&c["string"])),
        Some("notInList") => !list("list").contains(&expand(&c["string"])),
        Some("matches") => matches(),
        Some("notMatches") => !matches(),
        Some("anyOf") => conditions("conditions")
            .iter()
            .any(|c| cmake_condition_holds(c, preset_name)),
        Some("allOf") => conditions("conditions")
            .iter()
            .all(|c| cmake_condition_holds(c, preset_name)),
        Some("not") => !cmake_condition_holds(&c["condition"], preset_name),
        _ => true,
    }
}

/// The [`Task::source`] of what a `pyproject.toml` declares.
const PYPROJECT_SOURCE: &str = "pyproject.toml";

/// `task`, found in the workspace folder `root`, as it runs now: a Python
/// project's command names the interpreter that was selected when it was found
/// (#1373). `None` when the project has no such task any more, so the old
/// command never runs on an interpreter that is no longer the choice.
pub fn refreshed(task: Task, root: &Path) -> Option<Task> {
    if task.source != PYPROJECT_SOURCE {
        return Some(task);
    }
    let same = |now: &Task| now.label == task.label && now.runs_pytest == task.runs_pytest;
    pyproject_tasks(root).into_iter().find(same)
}

fn pyproject_tasks(root: &Path) -> Vec<Task> {
    let on_path = |tool: &str| crate::proc::find::on_path(tool).is_some();
    pyproject_tasks_on(root, &on_path)
}

/// Tasks for a `pyproject.toml`: its scripts and, when it mentions pytest,
/// pytest, run the way the project runs things (#1296). The runner comes
/// from what the project has, as `package_json_tasks` picks one from the
/// lockfile: `uv.lock` means uv, Poetry's lock or table means Poetry, PDM's
/// means PDM, then a project venv, then uv only when it is installed. A
/// Poetry project under `uv run` fails with "No `project` table found", and
/// a machine without uv fails every task. Each tool is used only when
/// `on_path` finds it: a Poetry repo set up with a plain `python -m venv`
/// offered nothing but `poetry run` tasks that failed with exit 127, while
/// its `.venv` would have run them.
fn pyproject_tasks_on(root: &Path, on_path: &dyn Fn(&str) -> bool) -> Vec<Task> {
    let Some(text) = read_first(root, &["pyproject.toml"]) else {
        return Vec::new();
    };
    let table = text.parse::<toml::Table>().unwrap_or_default();
    let tool = |name: &str| table.get("tool").and_then(|t| t.get(name));
    let venv = crate::python_env::VENV_NAMES
        .into_iter()
        .find(|v| crate::proc::find::runnable(&root.join(v).join("bin/python")));
    // (prefix for a script, the pytest command)
    let uv_on_path = on_path("uv");
    let uv_runs = root.join("uv.lock").exists() && uv_on_path;
    let poetry_runs = !uv_runs
        && (root.join("poetry.lock").exists() || tool("poetry").is_some())
        && on_path("poetry");
    let pdm_runs = !uv_runs
        && !poetry_runs
        && (root.join("pdm.lock").exists() || tool("pdm").is_some())
        && on_path("pdm");
    // A manually chosen interpreter takes precedence over auto-detected
    // tools.
    let chosen = crate::python_env::explicit_interpreter(root);
    let plain = !uv_runs && !poetry_runs && !pdm_runs && venv.is_none() && !uv_on_path;
    let interpreter = chosen.clone().or_else(|| {
        plain
            .then(crate::python_env::user_default_interpreter)
            .flatten()
    });
    let (label_prefix, pytest_label) = if uv_runs {
        (String::from("uv run "), String::from("uv run pytest"))
    } else if poetry_runs {
        (
            String::from("poetry run "),
            String::from("poetry run pytest"),
        )
    } else if pdm_runs {
        (String::from("pdm run "), String::from("pdm run pytest"))
    } else if let Some(venv) = venv {
        (
            format!("{venv}/bin/"),
            format!("{venv}/bin/python -m pytest"),
        )
    } else if uv_on_path {
        (String::from("uv run "), String::from("uv run pytest"))
    } else {
        (String::new(), String::from("python3 -m pytest"))
    };
    // A task keeps the label the project's own setup gives it whichever
    // interpreter runs it: a launch configuration names it by that.
    let (script_prefix, pytest) = match interpreter.as_deref() {
        Some(py) => {
            let Some((python, bin)) = crate::python_env::quote_path(py)
                .zip(py.parent().and_then(crate::python_env::quote_path))
            else {
                return Vec::new();
            };
            (format!("{bin}/"), format!("{python} -m pytest"))
        }
        None => (label_prefix.clone(), pytest_label.clone()),
    };
    // `[project.scripts]` and Poetry's scripts are entry points installed
    // into the venv's `bin/`, so any runner reaches them. `[tool.pdm.scripts]`
    // are PDM's own task definitions (`lint = "ruff check ."`), which only
    // `pdm run` understands: under the venv or uv they named a binary that
    // does not exist, and so they would under a chosen interpreter.
    let pdm_scripts = tool("pdm")
        .and_then(|p| p.get("scripts"))
        .and_then(|s| s.as_table())
        .filter(|_| pdm_runs);
    let script_tables = [
        table.get("project").and_then(|p| p.get("scripts")),
        tool("poetry").and_then(|p| p.get("scripts")),
    ];
    let mut names: Vec<(&String, &str)> = Vec::new();
    let entry_points = script_tables
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_table())
        .map(|scripts| (scripts, script_prefix.as_str()));
    for (scripts, prefix) in entry_points.chain(pdm_scripts.map(|s| (s, "pdm run "))) {
        for name in scripts.keys() {
            if !names.iter().any(|(n, _)| *n == name) {
                names.push((name, prefix));
            }
        }
    }
    let task = |label: String, command: String| Task {
        label,
        command,
        source: PYPROJECT_SOURCE.to_string(),
        is_build: false,
        is_default: false,
        problem_matcher: None,
        runs_pytest: false,
        is_background: false,
        vscode: None,
    };
    let mut out: Vec<Task> = names
        .into_iter()
        .map(|(name, prefix)| {
            // A quoted TOML key can hold shell syntax; the terminal runs this
            // line, so the name goes in as one word.
            let word = if needs_quote(name) {
                quote_word(name)
            } else {
                name.clone()
            };
            task(format!("{label_prefix}{word}"), format!("{prefix}{word}"))
        })
        .collect();
    if text.contains("pytest") {
        out.push(Task {
            runs_pytest: true,
            ..task(pytest_label, pytest)
        });
    }
    out
}

/// One task per (label, command line), first source winning. The label is
/// the identifier everything else keys on (`preLaunchTask`, the Run Task
/// picker), so a label the workspace declares must survive; the command is
/// what runs, so a distinct command must survive too. De-duplicating by
/// command line alone dropped a convention source's label whenever
/// tasks.json reused its command under another name, and the lookup then
/// reported "not found" for a task the workspace plainly declared (#336).
/// The one thing that still collapses is a true repeat: the same label
/// running the same line. A user who relabels `cargo build` sees it listed
/// under both names, by design. Two tasks sharing a label with DIFFERENT
/// commands both survive here; the lookups keyed on the label alone
/// (`preLaunchTask`, task-pane reuse) then resolve to the first, so a
/// workspace that reuses a label across commands gets first-source-wins at
/// the lookup, not in this list.
fn dedup(tasks: Vec<Task>) -> Vec<Task> {
    let mut seen = BTreeSet::new();
    tasks
        .into_iter()
        .filter(|t| seen.insert((t.label.clone(), t.command.clone())))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A project venv's `bin/python`, runnable as a real one is.
    fn venv_python(root: &Path) {
        use std::os::unix::fs::PermissionsExt;
        let python = root.join(".venv/bin/python");
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(&python, "").unwrap();
        std::fs::set_permissions(&python, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn commands(root: &Path) -> Vec<String> {
        discover_tasks(root)
            .into_iter()
            .map(|t| t.command)
            .collect()
    }

    fn task_commands(tasks: &[Task]) -> Vec<&str> {
        tasks.iter().map(|t| t.command.as_str()).collect()
    }

    /// The words a shell line splits into, and the cwd/env it sets up, as a
    /// real `sh` sees them: the program is swapped for a printer, so each
    /// argument comes back bracketed.
    fn shell_words(line: &str, program: &str) -> String {
        let probe = line.replacen(program, "printf '[%s]'", 1);
        let out = std::process::Command::new("sh")
            .args(["-c", &probe])
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    /// A workspace whose `.vscode/tasks.json` is `json`, with `sub` and
    /// `other` folders, and its real path (what `pwd` prints).
    fn tasks_workspace(json: &str) -> (tempfile::TempDir, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        for dir in [".vscode", "sub", "other"] {
            std::fs::create_dir(tmp.path().join(dir)).unwrap();
        }
        std::fs::write(tmp.path().join(".vscode/tasks.json"), json).unwrap();
        let root = tmp.path().canonicalize().unwrap();
        (tmp, root)
    }

    fn ctx_at(root: &Path) -> crate::dap::configs::SubstCtx {
        crate::dap::configs::SubstCtx {
            workspace_folder: root.to_path_buf(),
            ..Default::default()
        }
    }

    /// What `label`'s command line prints when `sh` runs it in `root`.
    fn run_task(root: &Path, label: &str) -> String {
        let tasks = discover_tasks(root);
        let task = tasks
            .iter()
            .find(|t| t.label == label)
            .unwrap_or_else(|| panic!("no task {label} in {tasks:?}"));
        let line = task.command_line(&ctx_at(root)).unwrap();
        let out = std::process::Command::new("sh")
            .args(["-c", &line])
            .current_dir(root)
            .env_remove("GREETING")
            .output()
            .unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    /// The commands with every runner on PATH, or none.
    fn py_commands(root: &Path, on_path: bool) -> Vec<String> {
        let tools: &[&str] = if on_path {
            &["uv", "poetry", "pdm"]
        } else {
            &[]
        };
        py_commands_with(root, tools)
    }

    /// The commands with only `tools` on PATH.
    fn py_commands_with(root: &Path, tools: &[&str]) -> Vec<String> {
        let selected = crate::python_env::explicit_interpreter(root)
            .or_else(crate::python_env::user_default_interpreter)
            .is_some();
        pyproject_tasks_on(root, &|tool: &str| tools.contains(&tool))
            .into_iter()
            .map(|t| {
                if !selected {
                    assert_eq!(t.label, t.command);
                }
                t.command
            })
            .collect()
    }

    const POETRY_PYPROJECT: &str = "[tool.poetry]\nname = \"calc\"\nversion = \"0.1.0\"\n\n[tool.poetry.group.dev.dependencies]\npytest = \"^8\"\n\n[tool.poetry.scripts]\ncalc = \"calc:main\"\n";

    /// A workspace with `package.json` scripts and the given tasks.json.
    fn npm_workspace(tasks_json: &str) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("package.json"),
            r#"{ "name": "demo", "scripts": { "build": "echo FULL-PROD-BUILD", "compile": "echo quick-compile" } }"#,
        )
        .unwrap();
        std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
        std::fs::write(tmp.path().join(".vscode/tasks.json"), tasks_json).unwrap();
        tmp
    }

    /// The #1515 repro: an npm workspaces repo whose scripts live in its
    /// packages, plus whatever `extra` files a test adds.
    fn js_monorepo(root_manifest: &str, extra: &[(&str, &str)]) -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let write = |rel: &str, text: &str| {
            let p = tmp.path().join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        write("package.json", root_manifest);
        write(
            "packages/web/package.json",
            r#"{ "name": "web", "scripts": { "dev": "echo web-dev", "build": "echo web-build" } }"#,
        );
        write(
            "packages/api/package.json",
            r#"{ "name": "api", "scripts": { "start": "echo api-start", "test": "echo api-test" } }"#,
        );
        for (rel, text) in extra {
            write(rel, text);
        }
        tmp
    }

    /// The tasks' labels, sorted: script order follows the JSON map's.
    fn labels(tasks: &[Task]) -> Vec<&str> {
        let mut out: Vec<&str> = tasks.iter().map(|t| t.label.as_str()).collect();
        out.sort_unstable();
        out
    }

    /// #1424: tasks.json command lines expand `${workspaceFolder}`/`${file}`
    /// safely without shell injection, preserve empty/spaced arguments, leave
    /// shell variables intact, apply `options.cwd`/`env`, and reject missing
    /// inputs or active files.
    #[test]
    fn a_tasks_json_line_expands_variables_quotes_args_and_applies_options() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".vscode")).unwrap();
        std::fs::write(
            tmp.path().join(".vscode/tasks.json"),
            r#"{"tasks": [
                {"label": "build", "command": "${workspaceFolder}/scripts/build.sh",
                 "args": ["-m", "fix bug", "${file}"],
                 "options": {"cwd": "${workspaceFolder}/web", "env": {"MODE": "it's"}}},
                {"label": "line", "command": "python3 ${file} ${env:CROFT_TEST_UNSET_VAR} ${HOME}"},
                {"label": "plain", "command": "npm run lint"},
                {"label": "empty", "command": "prog", "args": ["--name", "${env:CROFT_TEST_UNSET_VAR}", "f"]},
                {"label": "input", "command": "prog ${input:target}"}
            ]}"#,
        )
        .unwrap();
        let tasks = discover_tasks(tmp.path());
        let task = |label: &str| tasks.iter().find(|t| t.label == label).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("it's work");
        std::fs::create_dir_all(ws.join("web")).unwrap();
        let ctx = crate::dap::configs::SubstCtx {
            workspace_folder: ws.clone(),
            file: Some(ws.join("a;touch${IFS}pwned.rs")),
            ..Default::default()
        };
        let build = task("build").command_line(&ctx).unwrap();
        assert!(
            build.starts_with("(cd ") && build.contains("export MODE="),
            "{build}"
        );
        let program = build.rsplit(" && ").next().unwrap().trim_end_matches(')');
        let words = shell_words(program, program.split(" -m").next().unwrap());
        assert_eq!(
            words,
            format!(
                "[-m][fix bug][{}]",
                ws.join("a;touch${IFS}pwned.rs").display()
            )
        );
        let line = task("line").command_line(&ctx).unwrap();
        assert!(line.contains("${HOME}"), "{line}");
        let words = shell_words(&line, "python3");
        let home = std::env::var("HOME").unwrap_or_default();
        assert_eq!(
            words,
            format!("[{}][{home}]", ws.join("a;touch${IFS}pwned.rs").display())
        );
        assert!(!std::path::Path::new("pwned.rs").exists());
        assert_eq!(task("plain").command_line(&ctx).unwrap(), "npm run lint");
        assert_eq!(
            task("empty").command_line(&ctx).unwrap(),
            "prog --name '' f"
        );
        assert!(
            task("input")
                .command_line(&ctx)
                .unwrap_err()
                .contains("${input:target}: no answer")
        );
        let no_file = crate::dap::configs::SubstCtx {
            workspace_folder: PathBuf::from("/w"),
            ..Default::default()
        };
        assert!(
            task("build").command_line(&no_file).is_err(),
            "${{file}} with no file"
        );
    }

    /// #1441: `{ "value", "quoting" }` arguments and commands are kept, each
    /// one shell word quoted the way it asks.
    #[test]
    fn quoted_arguments_and_commands_are_kept_as_one_word() {
        let (_tmp, root) = tasks_workspace(
            r#"{ "version": "2.0.0", "tasks": [
                 { "label": "argobj", "type": "shell", "command": "echo",
                   "args": ["A", { "value": "two words", "quoting": "strong" }, "Z"] },
                 { "label": "kinds", "type": "shell", "command": "printf '[%s]'",
                   "args": [ { "value": "$NOPE stays", "quoting": "strong" },
                             { "value": "a b;c 'q'", "quoting": "escape" },
                             { "value": "say \"hi\" $GREETING", "quoting": "weak" },
                             { "value": "${workspaceFolder}/x y" },
                             { "value": "", "quoting": "escape" } ] },
                 { "label": "tool", "type": "process",
                   "command": { "value": "my tool", "quoting": "strong" }, "args": ["--v"] }
               ] }"#,
        );
        let tasks = discover_tasks(&root);
        let line = |label: &str| {
            tasks
                .iter()
                .find(|t| t.label == label)
                .unwrap()
                .command_line(&ctx_at(&root))
                .unwrap()
        };
        assert_eq!(line("argobj"), "echo A 'two words' Z");
        assert_eq!(run_task(&root, "argobj"), "A two words Z\n");
        assert_eq!(
            run_task(&root, "kinds"),
            format!(
                "[$NOPE stays][a b;c 'q'][say \"hi\" ][{}/x y][]",
                root.display()
            ),
            "strong keeps `$` literal, escape and weak keep one word, weak still expands"
        );
        assert_eq!(line("tool"), "'my tool' --v");
        let tool = tasks.iter().find(|t| t.label == "tool").unwrap();
        assert_eq!(tool.command, "'my tool' --v", "the picker shows it quoted");
    }

    /// #1441: top-level `options`, `command`, and `args` apply to tasks that
    /// omit them (keeping `dependsOn` compound), task-level options override
    /// key by key, and non-word commands/args are dropped.
    #[test]
    fn tasks_json_top_level_inheritance_and_odd_words() {
        let (_tmp1, root1) = tasks_workspace(
            r#"{ "version": "2.0.0",
                 "options": { "cwd": "${workspaceFolder}/sub", "env": { "GREETING": "hi", "A": "1", "B": "1" } },
                 "tasks": [
                   { "label": "where", "type": "shell", "command": "pwd; echo \"GREETING=$GREETING A=$A B=$B\"" },
                   { "label": "own", "type": "shell", "command": "pwd; echo \"A=$A B=$B\"",
                     "options": { "cwd": "${workspaceFolder}/other", "env": { "B": "2" } } }
                 ] }"#,
        );
        assert_eq!(
            run_task(&root1, "where"),
            format!("{}\nGREETING=hi A=1 B=1\n", root1.join("sub").display())
        );
        assert_eq!(
            run_task(&root1, "own"),
            format!("{}\nA=1 B=2\n", root1.join("other").display())
        );

        let (_tmp2, root2) = tasks_workspace(
            r#"{ "version": "2.0.0", "command": "echo", "args": ["top"], "type": "shell",
                 "tasks": [
                   { "label": "mine", "args": ["mine"] },
                   { "label": "none", "args": [] },
                   { "label": "bare" },
                   { "label": "both", "dependsOn": ["mine", "bare"] },
                   { "label": "own", "command": "echo own" }
                 ] }"#,
        );
        assert_eq!(run_task(&root2, "mine"), "top mine\n", "top args first");
        assert_eq!(run_task(&root2, "none"), "top\n", "empty args add nothing");
        assert_eq!(run_task(&root2, "bare"), "top\n");
        assert_eq!(
            run_task(&root2, "own"),
            "own\n",
            "own command drops top args"
        );
        let tasks2 = discover_tasks(&root2);
        let both = tasks2.iter().find(|t| t.label == "both").unwrap();
        assert!(both.is_compound_only());
        assert_eq!(both.depends_on(), &["mine", "bare"]);
        assert_eq!(both.command_line(&ctx_at(&root2)).unwrap(), "");

        let (_tmp3, root3) = tasks_workspace(
            r#"{ "version": "2.0.0", "tasks": [
                 { "label": "plain", "type": "shell", "command": "pwd" },
                 { "label": "odd", "type": "shell", "command": "echo",
                   "args": ["a", 7, { "quoting": "strong" }, { "value": ["x"] }, "b"] },
                 { "label": "numeric", "command": 42 }
               ] }"#,
        );
        let tasks3 = discover_tasks(&root3);
        let plain = tasks3.iter().find(|t| t.label == "plain").unwrap();
        assert_eq!(plain.command_line(&ctx_at(&root3)).unwrap(), "pwd");
        assert_eq!(run_task(&root3, "plain"), format!("{}\n", root3.display()));
        assert_eq!(run_task(&root3, "odd"), "a b\n");
        assert!(!tasks3.iter().any(|t| t.label == "numeric"));
    }

    /// #252, #1541: JSONC tasks.json preserves `isBackground` and raw
    /// `problemMatcher`, and an explicit `isDefault` build task wins over both
    /// earlier build-group entries and Makefile build targets.
    #[test]
    fn tasks_json_metadata_comments_and_default_build_selection() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Makefile"), "build:\n\ttrue\n").unwrap();
        std::fs::create_dir_all(tmp.path().join(".vscode")).unwrap();
        std::fs::write(
            tmp.path().join(".vscode/tasks.json"),
            r#"{
              // VS Code allows comments and trailing commas
              "version": "2.0.0",
              "tasks": [
                { "label": "watch", "command": "tsc --watch", "isBackground": true },
                { "label": "odd", "command": "tsc", "isBackground": "yes" },
                { "label": "cc", "command": "make", "problemMatcher": "$gcc" },
                { "label": "build A", "type": "shell", "command": "make a", "group": "build" },
                { "label": "full build", "type": "shell", "command": "nix", "args": ["build"],
                  "group": { "kind": "build", "isDefault": true }, /* default */ },
              ],
            }"#,
        )
        .unwrap();
        let tasks = discover_tasks(tmp.path());
        let find = |label: &str| tasks.iter().find(|t| t.label == label).unwrap();

        assert!(find("watch").is_background);
        assert!(!find("cc").is_background);
        assert!(!find("odd").is_background);
        assert_eq!(find("cc").problem_matcher, Some(serde_json::json!("$gcc")));
        assert_eq!(find("watch").problem_matcher, None);

        let full = find("full build");
        assert_eq!(full.command, "nix build");
        assert!(full.is_build);
        assert_eq!(
            default_build_task(&tasks).unwrap().label,
            "full build",
            "explicit isDefault outranks earlier build group and Makefile"
        );
    }

    /// #1185: npm provider tasks respect lockfile runner, `path`, and default
    /// build status; unsupported providers and `dependsOn` tasks stay listed
    /// and refuse with a reason; bare entries without command/provider are skipped.
    #[test]
    fn tasks_json_provider_compound_and_bare_entries() {
        let tmp_default = npm_workspace(
            r#"{ "version": "2.0.0", "tasks": [
                { "type": "npm", "script": "compile", "group": { "kind": "build", "isDefault": true },
                  "problemMatcher": [], "label": "npm: compile" } ] }"#,
        );
        let tasks = discover_tasks(tmp_default.path());
        let build = default_build_task(&tasks).unwrap();
        assert_eq!(build.label, "npm: compile");
        assert_eq!(
            build.command_line(&ctx_at(tmp_default.path())).unwrap(),
            "npm run compile"
        );

        let tmp_path = npm_workspace(
            r#"{ "tasks": [ { "type": "npm", "script": "compile", "path": "packages/app/" } ] }"#,
        );
        std::fs::write(tmp_path.path().join("pnpm-lock.yaml"), "").unwrap();
        let path_tasks = discover_tasks(tmp_path.path());
        let t = path_tasks
            .iter()
            .find(|t| t.source == "tasks.json")
            .unwrap();
        assert_eq!(t.label, "npm: compile - packages/app");
        let line = t.command_line(&ctx_at(tmp_path.path())).unwrap();
        assert!(
            line.starts_with("(cd ")
                && line.contains("/packages/app")
                && line.ends_with(" && pnpm run compile)"),
            "{line}"
        );

        let tmp_refused = npm_workspace(
            r#"{ "tasks": [
                { "type": "typescript", "tsconfig": "tsconfig.json", "group": { "kind": "build", "isDefault": true } },
                { "label": "Build all", "dependsOn": ["lint", "compile"] } ] }"#,
        );
        let refused_tasks = discover_tasks(tmp_refused.path());
        let build_refused = default_build_task(&refused_tasks).unwrap();
        assert_eq!(build_refused.label, "typescript task");
        let err = build_refused
            .command_line(&ctx_at(tmp_refused.path()))
            .unwrap_err();
        assert!(err.contains("type \"typescript\""), "{err}");
        let all = refused_tasks
            .iter()
            .find(|t| t.label == "Build all")
            .unwrap();
        assert!(all.is_compound_only());
        assert_eq!(all.depends_on(), &["lint", "compile"]);
        assert_eq!(all.command_line(&ctx_at(tmp_refused.path())).unwrap(), "");

        let tmp_bare = npm_workspace(
            r#"{ "tasks": [ { "label": "nothing" }, { "label": "shell-only", "type": "shell" },
                { "label": "lint", "type": "shell", "command": "eslint", "args": ["src"] } ] }"#,
        );
        let bare_tasks = discover_tasks(tmp_bare.path());
        assert!(
            !bare_tasks
                .iter()
                .any(|t| t.label == "nothing" || t.label == "shell-only")
        );
        let lint = bare_tasks.iter().find(|t| t.label == "lint").unwrap();
        assert_eq!(
            lint.command_line(&ctx_at(tmp_bare.path())).unwrap(),
            "eslint src"
        );
        assert_eq!(
            default_build_task(&bare_tasks).unwrap().label,
            "npm run build"
        );
    }

    /// #1081: Makefiles skip `::=`/`:::=` assignments and `define ... endef`
    /// blocks while emitting every target on multi-target and `::` rules;
    /// justfiles include quiet `@recipe:` rules (including `@build:` as build)
    /// while hiding `[private]` and `_name` recipes.
    #[test]
    fn makefile_and_justfile_parsers_handle_assignments_defines_multi_targets_and_quiet_private() {
        let mk = tempfile::tempdir().unwrap();
        std::fs::write(
            mk.path().join("Makefile"),
            "\
SHELL := /bin/bash
VERSION ::= 1.2.3
IMMEDIATE :::= 4.5.6
IMAGE ?= myapp
PATH = /usr/bin:/bin

define USAGE
Targets:
build: compile everything
endef
export USAGE

.PHONY: all build test lint fmt deps deploy help

all: build

build test: deps
\t@echo running $@

deps:
\t@echo deps

lint fmt:
\t@echo $@ ok

deploy::
\t@echo deploying

help:
\t@echo \"$$USAGE\"
",
        )
        .unwrap();
        let mk_cmds = commands(mk.path());
        assert_eq!(
            mk_cmds,
            vec![
                "make all",
                "make build",
                "make test",
                "make deps",
                "make lint",
                "make fmt",
                "make deploy",
                "make help",
            ]
        );
        let mk_tasks = discover_tasks(mk.path());
        assert!(
            mk_tasks
                .iter()
                .find(|t| t.command == "make build")
                .unwrap()
                .is_build
        );

        let jf = tempfile::tempdir().unwrap();
        std::fs::write(
            jf.path().join("justfile"),
            "\
set dotenv-load

version := \"1.2.3\"
alias b := build

# List recipes
default:
    @just --list

# Build quietly
@build:
    echo building {{version}}

# Run tests
test *args: build
    echo testing {{args}}

[private]
helper:
    echo helper

[group('ci'), private]
@quiet_helper:
    echo secret

_cleanup:
    echo cleanup

@_quiet_cleanup:
    echo secret cleanup

[private]
alias h := helper

[doc(\"not, private\")]
[group('ci')]
@lint:
    echo linting
",
        )
        .unwrap();
        let jf_tasks = discover_tasks(jf.path());
        let jf_cmds: Vec<String> = jf_tasks.iter().map(|t| t.command.clone()).collect();
        assert_eq!(
            jf_cmds,
            vec!["just default", "just build", "just test", "just lint"]
        );
        assert!(
            jf_tasks
                .iter()
                .find(|t| t.command == "just build")
                .unwrap()
                .is_build,
            "quiet @build: must still be detected as the build task"
        );
    }

    /// #1081 edge cases: ordinary `define = value` / `define += value`
    /// assignments do not swallow later rules, nested `define` blocks stay
    /// hidden until the outer `endef` while tab-prefixed `define`/`endef`
    /// lines in a body or recipe stay literal text, grouped rules (`a b &:`)
    /// do not emit a bogus `make &` task, computed target heads
    /// (`$(addprefix ...)`) are skipped whole, and targets literally named
    /// `include:` / `vpath:` still resolve as tasks while multi-token
    /// directives (`vpath %.c a:b`) do not.
    #[test]
    fn makefile_parser_handles_define_assignments_nesting_grouped_rules_and_directive_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        std::fs::write(
            p.join("Makefile"),
            "\
define = value
define += extra
define OUTER
define INNER
nested_fake:
endef
outer_fake:
endef
define SCRIPT_TAB_DEFINE
\tdefine helper
endef
define SCRIPT_TAB_ENDEF
\tendef
script_fake:
endef
define SCRIPT_EXPORT_NESTED
export define HELPER
override define HELPER2
private define HELPER3
endef
SCRIPT_CONT = echo hello \\
define not_a_define_block
define \\
CONT_HEADER
cont_header_fake:
endef
recipe_define:
\tdefine not_a_block
$(addprefix app-, build fake):
\t@true
vpath %.c src:lib
include:
\t@true
vpath:
\t@true
foo bar &:
\t@true
real_build:
\t@true
",
        )
        .unwrap();
        let labels: Vec<String> = discover_tasks(p).into_iter().map(|t| t.label).collect();
        for want in [
            "make recipe_define",
            "make include",
            "make vpath",
            "make foo",
            "make bar",
            "make real_build",
        ] {
            assert!(
                labels.contains(&want.to_string()),
                "missing {want} in {labels:?}"
            );
        }
        for bogus in [
            "make &",
            "make build",
            "make fake",
            "make app-,",
            "make nested_fake",
            "make outer_fake",
            "make script_fake",
            "make cont_header_fake",
        ] {
            assert!(
                !labels.contains(&bogus.to_string()),
                "bogus task {bogus} leaked into {labels:?}"
            );
        }
    }

    /// #1081: inside a `define` body a backslash-continued line swallows the
    /// next physical line, as GNU Make reads the body by logical lines. A
    /// `define` or `endef` there is variable text, so it neither nests a
    /// block (hiding every later target) nor closes one early (leaking the
    /// body's text as targets).
    #[test]
    fn makefile_define_body_continuations_hide_no_directives() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        std::fs::write(
            p.join("Makefile"),
            "\
define SCRIPT
echo hello \\
define helper
endef
build:
\t@echo built
define CONT_ENDEF
echo a \\
more \\
endef
inner_fake:
endef
after:
\t@true
",
        )
        .unwrap();
        let labels: Vec<String> = discover_tasks(p).into_iter().map(|t| t.label).collect();
        for want in ["make build", "make after"] {
            assert!(
                labels.contains(&want.to_string()),
                "missing {want} in {labels:?}"
            );
        }
        assert!(
            !labels.contains(&"make inner_fake".to_string()),
            "a continued `endef` closed the body early: {labels:?}"
        );
    }

    /// Empty workspaces yield no tasks; Makefile, justfile, package.json (with
    /// lockfile runner), and Cargo.toml each discover their convention tasks.
    #[test]
    fn discovers_makefile_justfile_package_json_and_cargo_conventions() {
        let empty = tempfile::tempdir().unwrap();
        assert!(discover_tasks(empty.path()).is_empty());

        let make_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            make_dir.path().join("Makefile"),
            "CC := gcc\n.PHONY: build test\nbuild: src/main.c\n\tgcc -o app src/main.c\ntest:\n\t./run-tests\n%.o: %.c\n\t$(CC) -c $<\n",
        )
        .unwrap();
        let make_cmds = commands(make_dir.path());
        assert!(
            make_cmds.contains(&"make build".to_string()),
            "{make_cmds:?}"
        );
        assert!(
            make_cmds.contains(&"make test".to_string()),
            "{make_cmds:?}"
        );
        assert!(
            !make_cmds
                .iter()
                .any(|c| c.contains('%') || c.contains(".PHONY") || c.contains("CC")),
            "{make_cmds:?}"
        );
        assert!(
            discover_tasks(make_dir.path())
                .iter()
                .any(|t| t.command == "make build" && t.is_build)
        );

        let just_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            just_dir.path().join("justfile"),
            "set shell := [\"bash\", \"-c\"]\nversion := \"1.0\"\n# deploy everything\ndeploy target=\"prod\":\n\techo deploying\nlint:\n\tcargo clippy\n",
        )
        .unwrap();
        let just_cmds = commands(just_dir.path());
        assert!(
            just_cmds.contains(&"just deploy".to_string()),
            "{just_cmds:?}"
        );
        assert!(
            just_cmds.contains(&"just lint".to_string()),
            "{just_cmds:?}"
        );
        assert!(
            !just_cmds
                .iter()
                .any(|c| c.contains("version") || c.contains("set ")),
            "{just_cmds:?}"
        );

        let pkg_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            pkg_dir.path().join("package.json"),
            r#"{"name":"x","scripts":{"build":"tsc","dev":"vite"}}"#,
        )
        .unwrap();
        std::fs::write(pkg_dir.path().join("pnpm-lock.yaml"), "").unwrap();
        let pkg_tasks = discover_tasks(pkg_dir.path());
        assert!(
            pkg_tasks
                .iter()
                .any(|t| t.command == "pnpm run build" && t.is_build)
        );
        assert!(pkg_tasks.iter().any(|t| t.command == "pnpm run dev"));

        let cargo_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            cargo_dir.path().join("Cargo.toml"),
            "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        let cargo_tasks = discover_tasks(cargo_dir.path());
        assert!(
            cargo_tasks
                .iter()
                .any(|t| t.command == "cargo build" && t.is_build)
        );
        assert!(cargo_tasks.iter().any(|t| t.command == "cargo test"));
    }

    /// #1361: Go modules get build/test/vet with `$go` matcher plus `go run .`
    /// only for root `package main` (ignoring tests, comments, `go:build ignore`),
    /// and bare Go/C files without manifests emit no tasks.
    #[test]
    fn go_module_tasks_detect_main_library_and_missing_manifests() {
        let no_manifest = tempfile::tempdir().unwrap();
        std::fs::write(no_manifest.path().join("main.go"), "package main\n").unwrap();
        std::fs::write(
            no_manifest.path().join("main.c"),
            "int main(void){return 0;}\n",
        )
        .unwrap();
        assert!(discover_tasks(no_manifest.path()).is_empty());

        let app = tempfile::tempdir().unwrap();
        std::fs::write(
            app.path().join("go.mod"),
            "module example.com/hello\n\ngo 1.22\n",
        )
        .unwrap();
        std::fs::write(
            app.path().join("main.go"),
            "// Command hello.\npackage main\n\nfunc main() {}\n",
        )
        .unwrap();
        let app_tasks = discover_tasks(app.path());
        assert_eq!(
            task_commands(&app_tasks),
            [
                "go build ./...",
                "go test ./...",
                "go vet ./...",
                "go run ."
            ]
        );
        assert_eq!(
            default_build_task(&app_tasks).unwrap().command,
            "go build ./..."
        );
        assert!(
            app_tasks
                .iter()
                .all(|t| t.problem_matcher == Some(serde_json::json!("$go")))
        );
        assert!(crate::problem_matchers::from_tasks_json(&serde_json::json!("$go")).is_some());

        let lib = tempfile::tempdir().unwrap();
        std::fs::write(lib.path().join("go.mod"), "module example.com/lib\n").unwrap();
        std::fs::write(lib.path().join("lib.go"), "package lib\n").unwrap();
        std::fs::write(lib.path().join("main_test.go"), "package main\n").unwrap();
        std::fs::write(
            lib.path().join("doc.go"),
            "/*\nUsage:\npackage main\n*/\npackage lib\n",
        )
        .unwrap();
        std::fs::write(
            lib.path().join("gen.go"),
            "//go:build ignore\n\npackage main\n",
        )
        .unwrap();
        assert_eq!(
            task_commands(&discover_tasks(lib.path())),
            ["go build ./...", "go test ./...", "go vet ./..."]
        );
    }

    /// #1361: CMake projects configure before building until `CMakeCache.txt`
    /// exists, attach `$gcc`, and follow `compile_commands.json` symlinks.
    #[test]
    fn cmake_build_folder_cache_and_clangd_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("CMakeLists.txt"),
            "cmake_minimum_required(VERSION 3.20)\nproject(hi C)\nadd_executable(hi main.c)\n",
        )
        .unwrap();
        let fresh = discover_tasks(tmp.path());
        assert_eq!(
            task_commands(&fresh),
            [
                "cmake -S . -B build",
                "cmake -S . -B build && cmake --build build",
                "ctest --test-dir build"
            ]
        );
        assert_eq!(
            default_build_task(&fresh).unwrap().problem_matcher,
            Some(serde_json::json!("$gcc"))
        );

        std::fs::create_dir_all(tmp.path().join("build")).unwrap();
        std::fs::write(tmp.path().join("build/CMakeCache.txt"), "").unwrap();
        let configured = discover_tasks(tmp.path());
        assert_eq!(
            default_build_task(&configured).unwrap().command,
            "cmake --build build"
        );

        let linked = tempfile::tempdir().unwrap();
        std::fs::write(linked.path().join("CMakeLists.txt"), "project(hi)\n").unwrap();
        std::fs::create_dir_all(linked.path().join("out/debug")).unwrap();
        std::fs::write(linked.path().join("out/debug/compile_commands.json"), "[]").unwrap();
        std::fs::write(linked.path().join("out/debug/CMakeCache.txt"), "").unwrap();
        std::os::unix::fs::symlink(
            "out/debug/compile_commands.json",
            linked.path().join("compile_commands.json"),
        )
        .unwrap();
        assert_eq!(
            task_commands(&discover_tasks(linked.path())),
            [
                "cmake -S . -B out/debug",
                "cmake --build out/debug",
                "ctest --test-dir out/debug"
            ]
        );
    }

    /// #1361: `CMakePresets.json` picks the first enabled visible configure
    /// preset, pairs its build/test presets or falls back to `binaryDir`,
    /// inherits `binaryDir`, and skips host-disabled presets.
    #[test]
    fn cmake_presets_selection_inheritance_and_host_conditions() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("CMakeLists.txt"), "project(hi)\n").unwrap();
        std::fs::write(
            tmp.path().join("CMakePresets.json"),
            r#"{"version": 3,
              "configurePresets": [
                {"name": "base", "hidden": true},
                {"name": "dev", "inherits": "base", "binaryDir": "${sourceDir}/out/${presetName}"},
                {"name": "release"}
              ],
              "buildPresets": [{"name": "rel-build", "configurePreset": "release"}, {"name": "dev-build", "configurePreset": "dev"}],
              "testPresets": [{"name": "dev-test", "configurePreset": "dev"}]}"#,
        )
        .unwrap();
        assert_eq!(
            task_commands(&discover_tasks(tmp.path())),
            [
                "cmake --preset dev",
                "cmake --preset dev && cmake --build --preset dev-build",
                "ctest --preset dev-test"
            ]
        );

        std::fs::create_dir_all(tmp.path().join("out/dev")).unwrap();
        std::fs::write(tmp.path().join("out/dev/CMakeCache.txt"), "").unwrap();
        let configured = discover_tasks(tmp.path());
        assert_eq!(
            default_build_task(&configured).unwrap().command,
            "cmake --build --preset dev-build"
        );

        // Configure preset without build/test presets uses binaryDir directly.
        std::fs::write(
            tmp.path().join("CMakePresets.json"),
            r#"{"version": 3, "configurePresets": [{"name": "dev", "binaryDir": "${sourceDir}/out/${presetName}"}]}"#,
        )
        .unwrap();
        assert_eq!(
            task_commands(&discover_tasks(tmp.path())),
            [
                "cmake --preset dev",
                "cmake --build out/dev",
                "ctest --test-dir out/dev"
            ]
        );

        // Inherited binaryDir from hidden base preset.
        let inherited = tempfile::tempdir().unwrap();
        std::fs::write(inherited.path().join("CMakeLists.txt"), "project(hi)\n").unwrap();
        std::fs::write(
            inherited.path().join("CMakePresets.json"),
            r#"{"version": 3, "configurePresets": [
                {"name": "base", "hidden": true, "binaryDir": "${sourceDir}/out/${presetName}"},
                {"name": "dev", "inherits": ["base"]}
            ]}"#,
        )
        .unwrap();
        assert_eq!(
            task_commands(&discover_tasks(inherited.path())),
            [
                "cmake --preset dev",
                "cmake --preset dev && cmake --build out/dev",
                "ctest --test-dir out/dev"
            ]
        );

        // Host conditions skip disabled presets (including inherited conditions).
        std::fs::write(
            inherited.path().join("CMakePresets.json"),
            r#"{"version": 3, "configurePresets": [
                {"name": "never", "condition": {"type": "equals", "lhs": "${hostSystemName}", "rhs": "Plan9"}},
                {"name": "off", "condition": {"type": "const", "value": false}},
                {"name": "base", "hidden": true, "condition": {"type": "not", "condition": {"type": "const", "value": true}}},
                {"name": "child", "inherits": "base"},
                {"name": "here", "condition": {"type": "notEquals", "lhs": "${hostSystemName}", "rhs": "Plan9"}}
            ]}"#,
        )
        .unwrap();
        assert_eq!(
            task_commands(&discover_tasks(inherited.path()))[0],
            "cmake --preset here"
        );
    }

    /// #336: deduplication collapses only exact `(label, command)` pairs (first
    /// source winning), preserves relabelled convention tasks, keeps distinct
    /// commands under a reused label in declaration order, and labels
    /// label-less entries by their full command line.
    #[test]
    fn task_deduplication_and_label_less_entries() {
        let relabel = tempfile::tempdir().unwrap();
        std::fs::write(
            relabel.path().join("Cargo.toml"),
            "[package]\nname = \"x\"\nversion = \"0.1.0\"\n",
        )
        .unwrap();
        std::fs::write(relabel.path().join("Makefile"), "build:\n\ttrue\n").unwrap();
        std::fs::create_dir_all(relabel.path().join(".vscode")).unwrap();
        std::fs::write(
            relabel.path().join(".vscode/tasks.json"),
            r#"{ "tasks": [
              { "label": "Build Project", "type": "shell", "command": "cargo build" },
              { "label": "make build", "type": "shell", "command": "make build" },
              { "label": "Build", "type": "shell", "command": "make build" },
              { "label": "Dup", "type": "shell", "command": "make a" },
              { "label": "Dup", "type": "shell", "command": "make b" }
            ] }"#,
        )
        .unwrap();
        let tasks = discover_tasks(relabel.path());
        let rows: Vec<(&str, &str, &str)> = tasks
            .iter()
            .map(|t| (t.label.as_str(), t.command.as_str(), t.source.as_str()))
            .collect();
        assert!(rows.iter().any(|r| r.0 == "Build Project"));
        assert!(rows.iter().any(|r| r.0 == "cargo build"), "{rows:?}");
        let make_repeats: Vec<_> = rows
            .iter()
            .filter(|r| (r.0, r.1) == ("make build", "make build"))
            .collect();
        assert_eq!(make_repeats.len(), 1, "exact repeat collapses: {rows:?}");
        assert_eq!(make_repeats[0].2, "tasks.json", "first source wins");
        assert!(rows.iter().any(|r| (r.0, r.1) == ("Build", "make build")));

        let dups: Vec<&str> = tasks
            .iter()
            .filter(|t| t.label == "Dup")
            .map(|t| t.command.as_str())
            .collect();
        assert_eq!(
            dups,
            ["make a", "make b"],
            "reused label keeps both commands"
        );
        assert_eq!(
            tasks
                .iter()
                .find(|t| t.label == "Dup")
                .map(|t| t.command.as_str()),
            Some("make a")
        );

        let labelless = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(labelless.path().join(".vscode")).unwrap();
        std::fs::write(
            labelless.path().join(".vscode/tasks.json"),
            r#"{ "tasks": [
              { "type": "shell", "command": "npm", "args": ["run", "build"] },
              { "type": "shell", "command": "npm", "args": ["run", "test"] },
              { "type": "shell", "command": "npm", "args": ["run", "lint"] }
            ] }"#,
        )
        .unwrap();
        let pairs: Vec<(String, String)> = discover_tasks(labelless.path())
            .into_iter()
            .map(|t| (t.label, t.command))
            .collect();
        for cmd in ["npm run build", "npm run test", "npm run lint"] {
            assert!(
                pairs.contains(&(cmd.to_string(), cmd.to_string())),
                "{cmd} missing from {pairs:?}"
            );
        }
    }

    #[test]
    fn pyproject_tasks_honor_a_selected_python_before_project_tools() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::write(root.join("pyproject.toml"), POETRY_PYPROJECT).unwrap();
        let external = root.join("one ' env");
        venv_python(&external);
        let py = external.join(".venv/bin/python");
        crate::python_env::set_workspace_explicit(root, Some(py.clone()));
        let commands = py_commands(root, true);
        assert_eq!(
            shlex::split(&commands[0]).unwrap(),
            [py.with_file_name("calc").display().to_string()]
        );
        assert_eq!(
            shlex::split(&commands[1]).unwrap(),
            [py.display().to_string(), "-m".into(), "pytest".into()]
        );
        // A launch configuration names a task by its label, so that stays, and
        // a task run again follows the interpreter selected since (#1373).
        let all = |_: &str| true;
        let chosen = pyproject_tasks_on(root, &all);
        crate::python_env::clear_workspace(root);
        let detected = pyproject_tasks_on(root, &all);
        let labels = |tasks: &[Task]| tasks.iter().map(|t| t.label.clone()).collect::<Vec<_>>();
        assert_eq!(labels(&chosen), labels(&detected));
        assert_ne!(chosen[0].command, detected[0].command);
        let before = pyproject_tasks(root).remove(0);
        crate::python_env::set_workspace_explicit(root, Some(py.clone()));
        let again = refreshed(before.clone(), root).unwrap();
        assert_eq!(again.label, before.label);
        assert_eq!(
            shlex::split(&again.command).unwrap(),
            [py.with_file_name("calc").display().to_string()]
        );
        crate::python_env::clear_workspace(root);

        // One the project no longer has is not run as it was, and a script
        // called like the pytest task is not taken for it.
        let gone = Task {
            label: String::from("poetry run gone"),
            ..before.clone()
        };
        assert_eq!(refreshed(gone, root), None);
        let twin = tempfile::tempdir().unwrap();
        std::fs::write(
            twin.path().join("pyproject.toml"),
            "[project]\nname = \"x\"\ndependencies = [\"pytest\"]\n\n[project.scripts]\n\
             pytest = \"x:main\"\n",
        )
        .unwrap();
        std::fs::write(twin.path().join("uv.lock"), "").unwrap();
        crate::python_env::set_workspace_explicit(twin.path(), Some(py.clone()));
        let tasks = pyproject_tasks(twin.path());
        for task in tasks {
            assert_eq!(refreshed(task.clone(), twin.path()), Some(task));
        }
        // Nor is the pytest task run in place of a script since removed.
        let script = pyproject_tasks(twin.path()).remove(0);
        std::fs::write(
            twin.path().join("pyproject.toml"),
            "[project]\nname = \"x\"\ndependencies = [\"pytest\"]\n",
        )
        .unwrap();
        assert_eq!(refreshed(script, twin.path()), None);
        crate::python_env::clear_workspace(twin.path());

        // PDM's own tasks only run under PDM, whatever interpreter is chosen.
        let pdm = tempfile::tempdir().unwrap();
        std::fs::write(
            pdm.path().join("pyproject.toml"),
            "[project]\nname = \"x\"\n\n[project.scripts]\nserve = \"x:main\"\n\n\
             [tool.pdm.scripts]\nlint = \"ruff check .\"\n",
        )
        .unwrap();
        std::fs::write(pdm.path().join("pdm.lock"), "").unwrap();
        crate::python_env::set_workspace_explicit(pdm.path(), Some(py.clone()));
        let commands = py_commands_with(pdm.path(), &["pdm"]);
        assert!(commands[0].ends_with("/serve"), "{commands:?}");
        assert_eq!(commands[1..], ["pdm run lint"]);
        crate::python_env::clear_workspace(pdm.path());

        // The user's fallback comes before a bare `python3`, not before the
        // project's own runner.
        crate::python_env::set_user_default(Some(py.clone()));
        assert_eq!(
            shlex::split(&py_commands(root, false)[1]).unwrap()[0],
            py.display().to_string()
        );
        assert_eq!(py_commands(root, true)[1], "poetry run pytest");
        crate::python_env::set_user_default(None);
    }

    /// #1296: `pyproject.toml` picks uv, Poetry, or PDM from lockfiles/tables
    /// when installed (even beside `.venv`), quotes shell syntax in script
    /// keys, and excludes `[tool.pdm.scripts]` when PDM is not running.
    #[test]
    fn pyproject_runner_selection_for_uv_poetry_pdm_and_quoting() {
        let uv = tempfile::tempdir().unwrap();
        std::fs::write(
            uv.path().join("pyproject.toml"),
            "[project]\nname = \"x\"\nversion = \"0\"\ndependencies = [\"pytest\"]\n\n[project.scripts]\n\"a; touch pwned\" = \"x:a\"\nserve = \"x.main:run\"\n",
        )
        .unwrap();
        assert_eq!(
            py_commands(uv.path(), true),
            ["uv run 'a; touch pwned'", "uv run serve", "uv run pytest"]
        );
        std::fs::write(uv.path().join("uv.lock"), "").unwrap();
        assert_eq!(
            py_commands_with(uv.path(), &["uv"]),
            ["uv run 'a; touch pwned'", "uv run serve", "uv run pytest"]
        );

        let poetry = tempfile::tempdir().unwrap();
        std::fs::write(poetry.path().join("pyproject.toml"), POETRY_PYPROJECT).unwrap();
        assert_eq!(
            py_commands(poetry.path(), true),
            ["poetry run calc", "poetry run pytest"]
        );
        venv_python(poetry.path());
        assert_eq!(
            py_commands_with(poetry.path(), &["poetry"]),
            ["poetry run calc", "poetry run pytest"],
            "installed tool wins over venv"
        );

        let poetry_lock = tempfile::tempdir().unwrap();
        std::fs::write(
            poetry_lock.path().join("pyproject.toml"),
            "[project]\nname = \"x\"\n\n[project.scripts]\nserve = \"x:run\"\n\n[dependency-groups]\ndev = [\"pytest\"]\n",
        )
        .unwrap();
        std::fs::write(poetry_lock.path().join("poetry.lock"), "").unwrap();
        assert_eq!(
            py_commands(poetry_lock.path(), true),
            ["poetry run serve", "poetry run pytest"]
        );

        let pdm = tempfile::tempdir().unwrap();
        std::fs::write(
            pdm.path().join("pyproject.toml"),
            "[project]\nname = \"x\"\n\n[project.scripts]\nserve = \"x:main\"\n\n[tool.pdm.scripts]\nlint = \"ruff check .\"\n\n[tool.pdm.dev-dependencies]\ntest = [\"pytest\"]\n",
        )
        .unwrap();
        std::fs::write(pdm.path().join("pdm.lock"), "").unwrap();
        assert_eq!(
            py_commands_with(pdm.path(), &["pdm"]),
            ["pdm run serve", "pdm run lint", "pdm run pytest"]
        );
        assert_eq!(
            py_commands_with(pdm.path(), &["uv"]),
            ["uv run serve", "uv run pytest"],
            "pdm scripts require pdm"
        );
        venv_python(pdm.path());
        assert_eq!(
            py_commands_with(pdm.path(), &[]),
            [".venv/bin/serve", ".venv/bin/python -m pytest"]
        );
    }

    /// #1296: when a project's declared runner is absent, tasks fall back to
    /// `.venv`, plain `.venv` projects use `.venv`, and projects with no tool
    /// or venv never emit `uv` (nor `pytest` unless mentioned).
    #[test]
    fn pyproject_venv_fallback_and_no_runner_cases() {
        let poetry = tempfile::tempdir().unwrap();
        std::fs::write(poetry.path().join("pyproject.toml"), POETRY_PYPROJECT).unwrap();
        venv_python(poetry.path());
        assert_eq!(
            py_commands_with(poetry.path(), &["uv"]),
            [".venv/bin/calc", ".venv/bin/python -m pytest"]
        );

        let pdm = tempfile::tempdir().unwrap();
        std::fs::write(
            pdm.path().join("pyproject.toml"),
            "[project]\nname = \"x\"\n\n[tool.pdm.dev-dependencies]\ntest = [\"pytest\"]\n",
        )
        .unwrap();
        std::fs::write(pdm.path().join("pdm.lock"), "").unwrap();
        venv_python(pdm.path());
        assert_eq!(
            py_commands_with(pdm.path(), &["poetry"]),
            [".venv/bin/python -m pytest"]
        );

        let uv = tempfile::tempdir().unwrap();
        std::fs::write(
            uv.path().join("pyproject.toml"),
            "[project]\nname = \"x\"\ndependencies = [\"pytest\"]\n",
        )
        .unwrap();
        std::fs::write(uv.path().join("uv.lock"), "").unwrap();
        venv_python(uv.path());
        assert_eq!(
            py_commands(uv.path(), false),
            [".venv/bin/python -m pytest"]
        );

        let plain_venv = tempfile::tempdir().unwrap();
        std::fs::write(
            plain_venv.path().join("pyproject.toml"),
            POETRY_PYPROJECT
                .replace("[tool.poetry]", "[tool.other]")
                .replace("tool.poetry.", "project."),
        )
        .unwrap();
        venv_python(plain_venv.path());
        assert_eq!(
            py_commands(plain_venv.path(), true),
            [".venv/bin/calc", ".venv/bin/python -m pytest"]
        );

        let bare = tempfile::tempdir().unwrap();
        std::fs::write(
            bare.path().join("pyproject.toml"),
            "[project]\nname = \"x\"\ndependencies = [\"pytest\"]\n\n[project.scripts]\nserve = \"x:run\"\n",
        )
        .unwrap();
        assert_eq!(
            py_commands(bare.path(), false),
            ["serve", "python3 -m pytest"]
        );
        std::fs::write(
            bare.path().join("pyproject.toml"),
            "[project]\nname = \"x\"\n",
        )
        .unwrap();
        assert!(py_commands(bare.path(), true).is_empty());
    }

    /// #1515: JS monorepo workspaces follow npm array, yarn `{ "packages" }`,
    /// and `pnpm-workspace.yaml` (outranking stale `workspaces`), running each
    /// package script from its own folder with the root lockfile's runner.
    #[test]
    fn js_monorepo_discovers_npm_yarn_and_pnpm_workspace_scripts() {
        let npm = js_monorepo(
            r#"{ "name": "mono", "private": true, "workspaces": ["packages/*"], "scripts": { "lint": "echo lint-all" } }"#,
            &[],
        );
        let npm_tasks = discover_tasks(npm.path());
        assert_eq!(
            labels(&npm_tasks),
            [
                "npm run lint",
                "npm: build - packages/web",
                "npm: dev - packages/web",
                "npm: start - packages/api",
                "npm: test - packages/api",
            ]
        );
        let build = npm_tasks
            .iter()
            .find(|t| t.label == "npm: build - packages/web")
            .unwrap();
        assert_eq!(build.source, "packages/web/package.json");
        let line = build.command_line(&ctx_at(npm.path())).unwrap();
        assert!(
            line.starts_with("(cd ")
                && line.contains("/packages/web")
                && line.ends_with(" && npm run build)"),
            "{line}"
        );

        let yarn = js_monorepo(
            r#"{ "private": true, "workspaces": { "packages": ["packages/web"] } }"#,
            &[("yarn.lock", "")],
        );
        let yarn_tasks = discover_tasks(yarn.path());
        assert_eq!(
            labels(&yarn_tasks),
            ["npm: build - packages/web", "npm: dev - packages/web"]
        );
        assert!(yarn_tasks.iter().any(|t| t.command == "yarn dev"));

        let pnpm = js_monorepo(
            r#"{ "private": true, "workspaces": ["packages/web"] }"#,
            &[
                (
                    "pnpm-workspace.yaml",
                    "# the monorepo\npackages:\n  - 'packages/*'   # every package\n  - \"!packages/web\"\ncatalog:\n  react: ^19\n",
                ),
                ("pnpm-lock.yaml", ""),
            ],
        );
        let pnpm_tasks = discover_tasks(pnpm.path());
        assert_eq!(
            labels(&pnpm_tasks),
            ["npm: start - packages/api", "npm: test - packages/api"]
        );
        let start = pnpm_tasks
            .iter()
            .find(|t| t.label.starts_with("npm: start"))
            .unwrap();
        assert!(
            start
                .command_line(&ctx_at(pnpm.path()))
                .unwrap()
                .ends_with(" && pnpm run start)")
        );
    }

    /// #1515: workspace scripts quote shell syntax, ignore undeclared folders,
    /// `node_modules`, and `!` globs, keep the root's `build` as the sole build
    /// default, and deduplicate against `.vscode/tasks.json`.
    #[test]
    fn js_monorepo_quoting_filtering_default_build_and_dedup() {
        let quoted = js_monorepo(
            r#"{ "workspaces": ["packages/*"] }"#,
            &[(
                "packages/web/package.json",
                r#"{ "scripts": { "check;false": "echo x", "build$(id)": "echo y" } }"#,
            )],
        );
        let q_tasks = discover_tasks(quoted.path());
        let ctx = ctx_at(quoted.path());
        for (label, suffix) in [
            (
                "npm: check;false - packages/web",
                " && npm run 'check;false')",
            ),
            (
                "npm: build$(id) - packages/web",
                " && npm run 'build$(id)')",
            ),
        ] {
            let line = q_tasks
                .iter()
                .find(|t| t.label == label)
                .unwrap()
                .command_line(&ctx)
                .unwrap();
            assert!(line.ends_with(suffix), "{label}: {line}");
        }

        let plain = js_monorepo(r#"{ "scripts": { "build": "echo root" } }"#, &[]);
        assert_eq!(labels(&discover_tasks(plain.path())), ["npm run build"]);

        let filtered = js_monorepo(
            r#"{ "workspaces": ["packages/**", "!packages/api"], "scripts": { "build": "echo root" } }"#,
            &[
                (
                    "packages/web/node_modules/dep/package.json",
                    r#"{ "scripts": { "postinstall": "echo no" } }"#,
                ),
                ("packages/empty/README.md", "no package here\n"),
                (
                    ".vscode/tasks.json",
                    r#"{ "tasks": [ { "type": "npm", "script": "build", "path": "packages/web" } ] }"#,
                ),
            ],
        );
        let tasks = discover_tasks(filtered.path());
        assert_eq!(
            labels(&tasks),
            [
                "npm run build",
                "npm: build - packages/web",
                "npm: dev - packages/web"
            ]
        );
        assert_eq!(default_build_task(&tasks).unwrap().label, "npm run build");
        assert_eq!(tasks.iter().filter(|t| t.is_build).count(), 1);
        let web_builds: Vec<&Task> = tasks
            .iter()
            .filter(|t| t.label == "npm: build - packages/web")
            .collect();
        assert_eq!(web_builds.len(), 1);
        assert_eq!(web_builds[0].source, "tasks.json");
    }

    /// #1412: `find_task` resolves `npm: <script>` across runners, prefers an
    /// explicit declared label over the alias, suggests a near label on miss,
    /// and non-tsconfig / space-containing files emit no `tsc:` tasks.
    #[test]
    fn find_task_matches_exact_npm_aliases_and_suggestions() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        std::fs::write(p.join("Makefile"), "build:\n\tcc main.c\n").unwrap();
        std::fs::write(p.join("jsconfig.json"), "{}").unwrap();
        std::fs::write(p.join("tsconfig base.json"), "{}").unwrap();
        let initial = discover_tasks(p);
        assert!(!initial.iter().any(|t| t.label.starts_with("tsc:")));
        assert_eq!(
            find_task(discover_tasks(p), "npm: build").map(|t| t.label),
            Err(Some(String::from("make build"))),
            "near match is suggested, not run"
        );
        assert_eq!(
            find_task(discover_tasks(p), "npm: deploy").map(|t| t.label),
            Err(None)
        );

        std::fs::write(
            p.join("package.json"),
            r#"{"name":"x","scripts":{"build":"tsc","test":"jest"}}"#,
        )
        .unwrap();
        std::fs::write(p.join("pnpm-lock.yaml"), "").unwrap();
        assert_eq!(
            find_task(discover_tasks(p), "npm: build").unwrap().command,
            "pnpm run build"
        );
        assert_eq!(
            find_task(discover_tasks(p), "npm: test").unwrap().command,
            "pnpm run test"
        );

        std::fs::create_dir(p.join(".vscode")).unwrap();
        std::fs::write(
            p.join(".vscode/tasks.json"),
            r#"{"version":"2.0.0","tasks":[{"label":"npm: build","type":"shell","command":"echo mine"}]}"#,
        )
        .unwrap();
        assert_eq!(
            find_task(discover_tasks(p), "npm: build").unwrap().source,
            "tasks.json",
            "declared label beats alias"
        );
    }

    /// #1412: `tsconfig*.json` tasks attach `$tsc`, prefer local
    /// `node_modules/.bin/tsc`, leave `package.json` build as default, quote
    /// shell syntax in filenames, and switch to `-b` when `references` exist.
    #[test]
    fn tsconfig_tasks_detect_local_tsc_quote_names_and_build_references() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path();
        std::fs::write(
            p.join("package.json"),
            r#"{"name":"x","scripts":{"build":"tsc"}}"#,
        )
        .unwrap();
        std::fs::write(p.join("pnpm-lock.yaml"), "").unwrap();
        std::fs::write(p.join("tsconfig.json"), "{}").unwrap();
        std::fs::write(p.join("tsconfig.app.json"), "{}").unwrap();

        let tsc = find_task(discover_tasks(p), "tsc: build - tsconfig.json").unwrap();
        assert_eq!(tsc.command, "tsc -p tsconfig.json");
        assert!(tsc.is_build);
        assert_eq!(
            tsc.problem_matcher,
            Some(serde_json::Value::String(String::from("$tsc")))
        );
        assert_eq!(
            find_task(discover_tasks(p), "tsc: build - tsconfig.app.json")
                .unwrap()
                .command,
            "tsc -p tsconfig.app.json"
        );
        let initial = discover_tasks(p);
        assert_eq!(
            default_build_task(&initial).map(|t| t.command.as_str()),
            Some("pnpm run build"),
            "package.json build script remains default build"
        );

        std::fs::create_dir_all(p.join("node_modules/.bin")).unwrap();
        std::fs::write(p.join("node_modules/.bin/tsc"), "").unwrap();
        std::fs::set_permissions(
            p.join("node_modules/.bin/tsc"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        assert_eq!(
            find_task(discover_tasks(p), "tsc: build - tsconfig.json")
                .unwrap()
                .command,
            "node_modules/.bin/tsc -p tsconfig.json"
        );

        let refs = tempfile::tempdir().unwrap();
        let r = refs.path();
        let evil = "tsconfig$(touch${IFS}PWNED).json";
        std::fs::write(r.join(evil), "{}").unwrap();
        std::fs::write(
            r.join("tsconfig.json"),
            "{\n  // solution\n  \"files\": [],\n  \"references\": [{ \"path\": \"./a\" }],\n}\n",
        )
        .unwrap();
        std::fs::write(r.join("tsconfig.empty.json"), r#"{"references": []}"#).unwrap();
        let tasks = discover_tasks(r);
        let cmd = |label: &str| {
            tasks
                .iter()
                .find(|t| t.label == label)
                .map(|t| t.command.as_str())
        };
        assert_eq!(
            cmd(&format!("tsc: build - {evil}")),
            Some("tsc -p 'tsconfig$(touch${IFS}PWNED).json'")
        );
        assert_eq!(
            cmd("tsc: build - tsconfig.json"),
            Some("tsc -b tsconfig.json")
        );
        assert_eq!(
            cmd("tsc: build - tsconfig.empty.json"),
            Some("tsc -p tsconfig.empty.json")
        );
    }

    /// #1065: a task's working directory is what croft can work out of
    /// `options.cwd`; one that hands the shell a variable croft does not
    /// expand (`${HOME}`) is unknown rather than a folder under the
    /// workspace named `${HOME}`.
    #[test]
    fn a_task_cwd_the_shell_must_expand_is_unknown() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join(".vscode")).unwrap();
        std::fs::write(
            tmp.path().join(".vscode/tasks.json"),
            r#"{"tasks": [
                {"label": "sub", "command": "make", "options": {"cwd": "subproj"}},
                {"label": "ws", "command": "make", "options": {"cwd": "${workspaceFolder}/web"}},
                {"label": "home", "command": "make", "options": {"cwd": "${HOME}/project"}},
                {"label": "none", "command": "make"}
            ]}"#,
        )
        .unwrap();
        let tasks = discover_tasks(tmp.path());
        let task = |label: &str| tasks.iter().find(|t| t.label == label).unwrap();
        let ctx = ctx_at(tmp.path());
        assert_eq!(
            task("sub").resolved_cwd(&ctx),
            Some(tmp.path().join("subproj"))
        );
        assert_eq!(task("ws").resolved_cwd(&ctx), Some(tmp.path().join("web")));
        assert_eq!(task("home").resolved_cwd(&ctx), None);
        assert_eq!(
            task("none").resolved_cwd(&ctx),
            Some(tmp.path().to_path_buf())
        );
        assert!(
            task("home")
                .command_line(&ctx)
                .unwrap()
                .starts_with("(cd ${HOME}"),
            "a folder croft cannot work out is still the shell's to expand"
        );
    }

    /// #1065: a relative `options.cwd` runs the task in the folder its
    /// matcher's `${cwd}` names, even when the shell's CDPATH holds another
    /// folder of that name, which `cd sub` would otherwise enter.
    #[cfg(unix)]
    #[test]
    fn a_relative_task_cwd_runs_where_its_matcher_looks_whatever_cdpath_says() {
        let (_tmp, root) = tasks_workspace(
            r#"{ "tasks": [ { "label": "where", "type": "shell", "command": "pwd",
                              "options": { "cwd": "sub" } } ] }"#,
        );
        let elsewhere = tempfile::tempdir().unwrap();
        std::fs::create_dir(elsewhere.path().join("sub")).unwrap();
        let tasks = discover_tasks(&root);
        let task = tasks.iter().find(|t| t.label == "where").unwrap();
        let ctx = ctx_at(&root);
        let line = task.command_line(&ctx).unwrap();
        let out = std::process::Command::new("sh")
            .args(["-c", &line])
            .current_dir(&root)
            .env("CDPATH", elsewhere.path())
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(out.stdout).unwrap(),
            format!("{}\n", root.join("sub").display()),
            "{line}"
        );
        assert_eq!(
            task.resolved_cwd(&ctx),
            Some(root.join("sub")),
            "the matcher's ${{cwd}} is the same folder"
        );
    }

    /// #967: missing predefined variables (`${relativeFile}`, `${lineNumber}`,
    /// `${selectedText}`, `${userHome}`, `${fileWorkspaceFolder}`,
    /// `${fileDirnameBasename}`, `${relativeFileDirname}`, `${/}`) expand, and
    /// unsupported variables (`${config:...}`, `${execPath}`, `${x}`) refuse
    /// loudly instead of becoming empty strings in bash.
    #[test]
    fn tasks_json_expands_new_predefined_vars_and_refuses_unknown_variables() {
        let (_tmp, root) = tasks_workspace(
            r#"{ "version": "2.0.0", "tasks": [
                 { "label": "vars", "type": "shell", "command": "echo",
                   "args": [
                     "rel=${relativeFile}",
                     "reldir=${relativeFileDirname}",
                     "dirbase=${fileDirnameBasename}",
                     "ws=${fileWorkspaceFolder}",
                     "line=${lineNumber}",
                     "sel=${selectedText}",
                     "sep=${/}"
                   ] },
                 { "label": "cfg", "type": "shell", "command": "${config:python.defaultInterpreterPath}", "args": ["app.py"] },
                 { "label": "unknown", "type": "shell", "command": "pytest ${unknownVar}" },
                 { "label": "bad-ws", "type": "shell", "command": "ls ${workspaceFolder:nope}" }
               ] }"#,
        );
        let tasks = discover_tasks(&root);
        let task = |label: &str| tasks.iter().find(|t| t.label == label).unwrap();
        let ctx = crate::dap::configs::SubstCtx {
            workspace_folder: root.clone(),
            file: Some(root.join("sub/app.py")),
            line_number: Some(23),
            selected_text: Some(String::from("a b;touch pwn")),
            ..Default::default()
        };
        let line = task("vars").command_line(&ctx).unwrap();
        assert!(line.contains("rel=sub/app.py"), "{line}");
        assert!(line.contains("reldir=sub"), "{line}");
        assert!(line.contains("dirbase=sub"), "{line}");
        assert!(line.contains(&format!("ws={}", root.display())), "{line}");
        assert!(line.contains("line=23"), "{line}");
        assert!(
            line.contains("sel='a b;touch pwn'"),
            "selectedText with spaces/semicolon must be shell-quoted: {line}"
        );
        assert!(
            line.contains(&format!("sep={}", std::path::MAIN_SEPARATOR_STR)),
            "{line}"
        );
        let cfg_err = task("cfg").command_line(&ctx).unwrap_err();
        assert!(
            cfg_err.contains("${config:python.defaultInterpreterPath}"),
            "{cfg_err}"
        );
        let unk_err = task("unknown").command_line(&ctx).unwrap_err();
        assert!(unk_err.contains("${unknownVar}"), "{unk_err}");
        let ws_err = task("bad-ws").command_line(&ctx).unwrap_err();
        assert!(ws_err.contains("${workspaceFolder:nope}"), "{ws_err}");
    }

    /// #967: OS-specific override blocks (`linux`, `osx`, `windows`) apply at
    /// both top level and task level, merging `options.env` key by key.
    #[test]
    fn tasks_json_applies_os_specific_overrides_at_top_level_and_task_level() {
        let (_tmp, root) = tasks_workspace(
            r#"{
                 "version": "2.0.0",
                 "options": { "env": { "SHARED": "base", "OS": "generic" } },
                 "linux": { "options": { "env": { "OS": "linux-top" } } },
                 "tasks": [
                   {
                     "label": "os-specific",
                     "type": "shell",
                     "command": "echo generic",
                     "linux": { "command": "echo on-linux", "options": { "cwd": "${workspaceFolder}/sub", "env": { "EXTRA": "1" } } },
                     "osx": { "command": "echo on-osx" },
                     "windows": { "command": "cmd /c build.bat" }
                   },
                   {
                     "label": "linux-only",
                     "type": "shell",
                     "linux": { "command": "./build.sh" }
                   }
                 ]
               }"#,
        );
        let linux = vscode_tasks_for_os(&root, "linux");
        let t_linux = linux.iter().find(|t| t.label == "os-specific").unwrap();
        let line = t_linux.command_line(&ctx_at(&root)).unwrap();
        assert!(line.contains("echo on-linux"), "{line}");
        assert!(line.contains("OS='linux-top'"), "{line}");
        assert!(line.contains("SHARED='base'"), "{line}");
        assert!(line.contains("EXTRA='1'"), "{line}");
        assert!(line.contains("/sub"), "{line}");
        assert!(
            linux.iter().any(|t| t.label == "linux-only"),
            "task whose command lives only in linux override is runnable on linux"
        );

        let osx = vscode_tasks_for_os(&root, "osx");
        let t_osx = osx.iter().find(|t| t.label == "os-specific").unwrap();
        let osx_line = t_osx.command_line(&ctx_at(&root)).unwrap();
        assert!(osx_line.contains("echo on-osx"), "{osx_line}");
        assert!(osx_line.contains("OS='generic'"), "{osx_line}");
        assert!(
            !osx.iter().any(|t| t.label == "linux-only"),
            "linux-only task has no command on osx"
        );

        let win = vscode_tasks_for_os(&root, "windows");
        let t_win = win.iter().find(|t| t.label == "os-specific").unwrap();
        assert!(
            t_win
                .command_line(&ctx_at(&root))
                .unwrap()
                .contains("cmd /c build.bat")
        );
    }

    /// #967: `resolve_execution_plan` orders sequential, parallel, and diamond
    /// `dependsOn` graphs, deduplicates shared deps, and refuses missing labels
    /// and cycles up front.
    #[test]
    fn tasks_json_resolves_depends_on_sequence_parallel_diamond_missing_and_cycles() {
        let (_tmp, root) = tasks_workspace(
            r#"{ "version": "2.0.0", "tasks": [
                 { "label": "codegen", "type": "shell", "command": "echo codegen" },
                 { "label": "lint", "type": "shell", "command": "echo lint", "dependsOn": "codegen" },
                 { "label": "typecheck", "type": "shell", "command": "echo tc", "dependsOn": ["codegen"] },
                 { "label": "seq-all", "dependsOn": ["lint", "typecheck"], "dependsOrder": "sequence" },
                 { "label": "par-all", "dependsOn": ["lint", "typecheck"], "dependsOrder": "parallel" },
                 { "label": "missing-dep", "type": "shell", "command": "echo x", "dependsOn": ["ghost"] },
                 { "label": "cyc-a", "type": "shell", "command": "echo a", "dependsOn": ["cyc-b"] },
                 { "label": "cyc-b", "type": "shell", "command": "echo b", "dependsOn": ["cyc-a"] }
               ] }"#,
        );
        let tasks = discover_tasks(&root);
        let find = |l: &str| tasks.iter().find(|t| t.label == l).unwrap().clone();

        let seq = resolve_execution_plan(find("seq-all"), &tasks).unwrap();
        let seq_labels: Vec<&str> = seq.iter().map(|n| n.task.label.as_str()).collect();
        assert_eq!(seq_labels, ["codegen", "lint", "typecheck", "seq-all"]);
        // In sequence mode, typecheck waits for lint (idx 1) as well as codegen (idx 0).
        assert!(seq[2].deps.contains(&0) && seq[2].deps.contains(&1));

        let par = resolve_execution_plan(find("par-all"), &tasks).unwrap();
        let par_labels: Vec<&str> = par.iter().map(|n| n.task.label.as_str()).collect();
        assert_eq!(par_labels, ["codegen", "lint", "typecheck", "par-all"]);
        // In parallel mode, lint and typecheck both depend only on codegen (idx 0).
        assert_eq!(par[1].deps, [0]);
        assert_eq!(par[2].deps, [0]);
        assert_eq!(par[3].deps, [1, 2]);

        let miss = resolve_execution_plan(find("missing-dep"), &tasks).unwrap_err();
        assert!(miss.contains("ghost"), "{miss}");

        let cyc = resolve_execution_plan(find("cyc-a"), &tasks).unwrap_err();
        assert!(cyc.contains("circular dependsOn"), "{cyc}");
    }

    /// Sequential dependencies gate their whole subtree. Invalid entries
    /// cannot disappear and leave a build free to run by itself.
    #[test]
    fn task_plans_gate_nested_dependencies_and_refuse_malformed_entries() {
        let (_tmp, root) = tasks_workspace(
            r#"{"tasks":[
            {"label":"lint","command":"echo lint"},
            {"label":"generate","command":"echo generate"},
            {"label":"compile","dependsOn":"generate","command":"echo compile"},
            {"label":"test","dependsOn":["lint","compile"],"command":"echo test"},
            {"label":"check","dependsOn":"generate","command":"echo check"},
            {"label":"assets","command":"echo assets"},
            {"label":"bundle","dependsOn":["generate","assets"],"dependsOrder":"sequence","command":"echo bundle"},
            {"label":"ship","dependsOn":["check","bundle"],"dependsOrder":"sequence"},
            {"label":"last","command":"echo last"},
            {"label":"shared","dependsOn":["check","generate","last"],"dependsOrder":"sequence"},
            {"label":"bad","command":"echo bad","dependsOn":["lint",{"unknown":"oops"}]},
            {"label":"bad order","command":"echo bad","dependsOn":"lint","dependsOrder":"other"},
            {"label":"bad env","command":"echo ok","options":{"env":{"A":"${notSupported}"}}},
            {"label":"unsafe","command":"echo","args":["${selectedText}"]}
        ]}"#,
        );
        let tasks = discover_tasks(&root);
        let find = |label: &str| tasks.iter().find(|t| t.label == label).unwrap();
        let plan = resolve_execution_plan(find("test").clone(), &tasks).unwrap();
        assert_eq!(plan[1].task.label, "generate");
        assert_eq!(plan[1].deps, [0]);
        // A prerequisite another branch already ran opens no gate: `assets`
        // still waits for `check`, which comes before the whole of `bundle`,
        // and `last` for `check` beyond the shared `generate`.
        for (name, waiting) in [("ship", "assets"), ("shared", "last")] {
            let plan = resolve_execution_plan(find(name).clone(), &tasks).unwrap();
            let at = |label: &str| plan.iter().position(|n| n.task.label == label).unwrap();
            let deps = &plan[at(waiting)].deps;
            assert!(deps.contains(&at("check")), "{waiting}: {deps:?}");
            assert!(deps.contains(&at("generate")), "{waiting}: {deps:?}");
        }
        for (name, key) in [
            ("bad", "dependsOn"),
            ("bad order", "dependsOrder"),
            ("bad env", "${notSupported}"),
        ] {
            assert!(
                find(name)
                    .command_line(&ctx_at(&root))
                    .unwrap_err()
                    .contains(key)
            );
        }
        let mut ctx = ctx_at(&root);
        ctx.file = Some(root.join("app.py"));
        ctx.selected_text = Some(String::from("first\nsecond"));
        assert!(
            find("unsafe")
                .command_line(&ctx)
                .unwrap_err()
                .contains("${selectedText}")
        );
    }
}
