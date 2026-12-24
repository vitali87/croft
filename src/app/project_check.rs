//! Plan and collect explicit whole-project checks. The startup and save
//! worker in `bottom_panel` only schedules TypeScript automatically.

use super::*;
use crate::build_matchers::BuildDiag;
use std::process::{Command as ProcessCommand, Output};
use std::sync::atomic::AtomicBool;

/// One checker tool inside a whole-project check (#256, #1013, #1291).
pub(super) struct ProjectCheckTool {
    /// Short tool name used for matcher selection, diagnostics source tagging,
    /// and multi-tool status summaries (`"tsc"`, `"ruff"`, `"ty"`, `"cargo"`,
    /// `"go"`, `"eslint"`).
    pub(super) label: &'static str,
    /// One or more command invocations belonging to this tool (e.g. one
    /// `tsc -p` per referenced tsconfig).
    pub(super) commands: Vec<(std::ffi::OsString, Vec<String>)>,
    /// Extra PATH directories needed by this tool (e.g. managed node or go dir).
    pub(super) extra_path: Vec<PathBuf>,
}

/// Completed output of one checker tool in a whole-project check (#1013).
pub(super) struct ProjectCheckToolResult {
    pub(super) label: &'static str,
    pub(super) outcome: std::io::Result<std::process::Output>,
}

/// What Problems: Check Whole Project runs (#256, #1013, #1291).
pub(super) enum ProjectCheck {
    /// Each tool in turn, with their diagnostics merged and reported per tool.
    Run(Vec<ProjectCheckTool>),
    /// The root tsconfig names no files and no references, and no other
    /// project checker applies: tsc would compile nothing and exit clean.
    Empty,
}

impl ProjectCheckTool {
    fn single(
        label: &'static str,
        program: std::ffi::OsString,
        args: &[&str],
        extra_path: Vec<PathBuf>,
    ) -> Self {
        Self {
            label,
            commands: vec![(program, args.iter().map(|arg| arg.to_string()).collect())],
            extra_path,
        }
    }

    /// Run every referenced tsconfig even if one reports diagnostics.
    /// A spawn failure affects this tool only. Each invocation retains
    /// the existing session, timeout, output cap and cancellation rules.
    pub(super) fn run(self, cwd: &Path, unwanted: &AtomicBool) -> ProjectCheckToolResult {
        let label = self.label;
        let mut merged: std::io::Result<Output> = Err(std::io::Error::other("no checker to run"));
        for (program, args) in self.commands {
            let mut command = ProcessCommand::new(program);
            command.current_dir(cwd).args(args);
            if !self.extra_path.is_empty() {
                command.env("PATH", crate::lsp::install::prepend_paths(&self.extra_path));
            }
            let Some(output) = App::run_project_checker(&mut command, unwanted) else {
                merged = Err(std::io::ErrorKind::Interrupted.into());
                break;
            };
            match (&mut merged, output) {
                (Ok(first), Ok(mut next)) => {
                    first.stdout.push(b'\n');
                    first.stdout.append(&mut next.stdout);
                    first.stderr.push(b'\n');
                    first.stderr.append(&mut next.stderr);
                    if !next.status.success() {
                        first.status = next.status;
                    }
                }
                (_, Err(err)) => {
                    merged = Err(err);
                    break;
                }
                (_, Ok(output)) => merged = Ok(output),
            }
        }
        ProjectCheckToolResult {
            label,
            outcome: merged,
        }
    }
}

impl App {
    /// Build the explicit plan without installing anything. Use local Node
    /// packages and prefer a Python tool in the workspace's virtualenv.
    pub(super) fn project_check_command(root: &Path) -> Option<ProjectCheck> {
        let tsc = Self::tsc_project_check(root);
        let empty_tsconfig = matches!(tsc, Some(ProjectCheck::Empty));
        let mut tools = match tsc {
            Some(ProjectCheck::Run(runs)) => runs,
            _ => Vec::new(),
        };
        if crate::lsp::manager::workspace_uses_eslint(root) {
            // The bundled stylish formatter works in ESLint 8, 9 and 10.
            let bin = if cfg!(windows) {
                "eslint.cmd"
            } else {
                "eslint"
            };
            let local = root.join("node_modules/.bin").join(bin);
            tools.push(ProjectCheckTool::single(
                "eslint",
                local.into_os_string(),
                &["--format", "stylish", "--no-color", "."],
                crate::node::dir().into_iter().collect(),
            ));
        }
        if [
            "pyproject.toml",
            "ruff.toml",
            ".ruff.toml",
            "ty.toml",
            "setup.cfg",
            "setup.py",
        ]
        .iter()
        .any(|marker| root.join(marker).is_file())
        {
            let start = tools.len();
            for (name, args) in [
                (
                    "ruff",
                    &[
                        "check",
                        "--no-fix",
                        "--no-fix-only",
                        "--output-format=concise",
                        ".",
                    ][..],
                ),
                ("ty", &["check", "--output-format", "concise", "."][..]),
            ] {
                if let Some(program) = Self::resolve_python_tool(root, name) {
                    tools.push(ProjectCheckTool::single(name, program, args, Vec::new()));
                }
            }
            if start == tools.len() {
                tools.push(ProjectCheckTool::single(
                    "ruff",
                    "ruff".into(),
                    &[
                        "check",
                        "--no-fix",
                        "--no-fix-only",
                        "--output-format=concise",
                        ".",
                    ],
                    Vec::new(),
                ));
            }
        }
        if root.join("Cargo.toml").is_file() {
            tools.push(ProjectCheckTool::single(
                "cargo",
                "cargo".into(),
                &["check", "--workspace", "--message-format=short"],
                Vec::new(),
            ));
        }
        if root.join("go.mod").is_file() {
            let program = crate::proc::find::go().unwrap_or_else(|| PathBuf::from("go"));
            tools.push(ProjectCheckTool::single(
                "go",
                program.into_os_string(),
                &["vet", "./..."],
                crate::proc::find::go_dir_off_path().into_iter().collect(),
            ));
        }
        if tools.is_empty() {
            empty_tsconfig.then_some(ProjectCheck::Empty)
        } else {
            Some(ProjectCheck::Run(tools))
        }
    }

    fn resolve_python_tool(root: &Path, name: &str) -> Option<std::ffi::OsString> {
        let bin = if cfg!(windows) {
            format!("{name}.exe")
        } else {
            name.to_string()
        };
        let sub = if cfg!(windows) { "Scripts" } else { "bin" };
        for venv in [".venv", "venv"] {
            let candidate = root.join(venv).join(sub).join(&bin);
            if crate::proc::find::runnable(&candidate) {
                return Some(candidate.into_os_string());
            }
        }
        // Both commands have the same package and binary names. Use the
        // server installer's PATH and managed-tool lookup without installing.
        crate::lsp::install::uv_command(name, name, None).map(Into::into)
    }

    /// Keep background TypeScript refreshes separate from the other tools.
    /// The project pane owns the combined result and replaces only its own
    /// batch. Preserve terminal, task and language server diagnostics.
    pub(super) fn publish_project_rows(&mut self, cwd: &Path, mut rows: Vec<BuildDiag>) -> bool {
        rows.extend_from_slice(&self.project_check_extra);
        self.project_check_rows = rows.len();
        let changed = self.install_build_diags(
            Self::PROJECT_CHECK_ID,
            Some(cwd),
            rows,
            crate::build_matchers::DEFAULT_TABSTOP,
        );
        let panel = self.rebuild_problems();
        self.refresh_problems_badge();
        changed || panel
    }

    /// Cargo and Go normally report on stderr. A checker can exit nonzero
    /// because it found problems, or fail before checking any files. Include
    /// the latter in the verdict even if another tool succeeded.
    pub(super) fn apply_project_check_results(
        &mut self,
        cwd: &Path,
        results: Vec<ProjectCheckToolResult>,
        announce: bool,
    ) -> bool {
        let multi = results.len() > 1;
        let mut summaries = Vec::new();
        let mut failure = None;
        let mut ts = Vec::new();
        let mut extra = Vec::new();
        for ProjectCheckToolResult { label, outcome } in results {
            let out = match outcome {
                Ok(out) => out,
                Err(e) => {
                    summaries.push(format!("{label}: unavailable"));
                    failure.get_or_insert_with(|| format!("Could not run {label}: {e}"));
                    continue;
                }
            };
            let stdout = String::from_utf8_lossy(&out.stdout);
            let stderr = String::from_utf8_lossy(&out.stderr);
            let mut rows = self.matchers.scan_batch(&stdout, label);
            rows.extend(self.matchers.scan_batch(&stderr, label));
            crate::build_matchers::identify_columns(rows.iter_mut(), label, self.build_column_unit);
            if rows.is_empty() && !out.status.success() {
                let why = Self::first_meaningful_line(&stderr)
                    .or_else(|| Self::first_meaningful_line(&stdout))
                    .unwrap_or_else(|| String::from("no output"));
                summaries.push(format!("{label}: failed"));
                failure.get_or_insert_with(|| {
                    if label == "tsc" {
                        format!("The project checker failed: {why}")
                    } else {
                        format!("The project checker failed: {label}: {why}")
                    }
                });
                continue;
            }
            for row in &mut rows {
                if matches!(row.source.as_str(), "build" | "lint") {
                    row.source = label.to_string();
                }
            }
            summaries.push(format!("{label}: {}", rows.len()));
            if label == "tsc" {
                ts.extend(rows);
            } else {
                extra.extend(rows);
            }
        }
        if !announce && failure.is_some() {
            return false;
        }
        if announce {
            self.project_check_extra = extra;
            self.problems.workspace_reported = failure.is_none();
        }
        let changed = self.publish_project_rows(cwd, ts);
        if !announce {
            return changed;
        }
        self.status = match failure {
            Some(_) if multi => format!(
                "Whole-project check finished with errors ({})",
                summaries.join(", ")
            ),
            Some(reason) => reason,
            None => {
                let total = match self.project_check_count() {
                    0 => String::from("no problems"),
                    1 => String::from("1 problem"),
                    n => format!("{n} problems"),
                };
                let detail = if multi {
                    format!(" ({})", summaries.join(", "))
                } else {
                    String::new()
                };
                format!("Whole-project check: {total}{detail}")
            }
        };
        true
    }

    #[cfg(all(test, unix))]
    pub(crate) fn finish_project_check_tools_for_test(
        &mut self,
        cwd: &Path,
        tools: Vec<(&'static str, &str, &str, bool)>,
    ) {
        use std::os::unix::process::ExitStatusExt;
        let results = tools
            .into_iter()
            .map(|(label, stdout, stderr, success)| ProjectCheckToolResult {
                label,
                outcome: Ok(Output {
                    status: std::process::ExitStatus::from_raw(if success { 0 } else { 256 }),
                    stdout: stdout.as_bytes().to_vec(),
                    stderr: stderr.as_bytes().to_vec(),
                }),
            })
            .collect();
        self.apply_project_check_results(cwd, results, true);
    }
}
