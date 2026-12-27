//! Run .NET tests with the line-oriented VSTest console logger.

use super::*;

/// Absolute path to `dotnet`: `PATH`, then `$DOTNET_ROOT`, `$HOME/.dotnet`,
/// and the standard macOS/Linux installer prefixes (#2021).
pub(super) fn dotnet_binary() -> PathBuf {
    crate::proc::find::dotnet().unwrap_or_else(|| PathBuf::from("dotnet"))
}

/// `dotnet <args>` in `root` (#2021).
pub(super) fn dotnet_cmd<S: AsRef<std::ffi::OsStr>>(root: &Path, args: &[S]) -> Command {
    let mut cmd = crate::proc::command_at("dotnet", dotnet_binary());
    cmd.args(args)
        // Keep VSTest's headers and result labels predictable in this child.
        .env("DOTNET_CLI_UI_LANGUAGE", "en-US")
        .env("VSLANG", "1033")
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

/// Run `dotnet test ...` and stream finished test results into the Testing
/// panel (#2021).
pub(super) fn run_dotnet<S: AsRef<std::ffi::OsStr>>(
    tx: &EpochTx,
    root: &Path,
    args: &[S],
) -> Option<bool> {
    let cmd = dotnet_cmd(root, args);
    run_streaming(tx, cmd, one(crate::testing::dotnet::parse_result_line))
}

/// Run the one test `name`. A run can take in more than that test, so how it
/// went is that test's own outcome, and the next run is tried until one
/// reports it.
pub(super) fn run_dotnet_case(tx: &EpochTx, root: &Path, name: &str) -> Option<bool> {
    let frameworks = crate::testing::dotnet::frameworks(root);
    let runs = crate::testing::dotnet::one_runs(name, frameworks);
    run_dotnet_case_cmds(tx, runs.iter().map(|args| dotnet_cmd(root, args)), name)
}

pub(super) fn run_dotnet_case_cmds(
    tx: &EpochTx,
    cmds: impl Iterator<Item = Command>,
    name: &str,
) -> Option<bool> {
    let mut exited_ok = false;
    for cmd in cmds {
        let mut passed = None;
        exited_ok = run_streaming(tx, cmd, |line| {
            let case = crate::testing::dotnet::parse_result_line(line);
            if let Some(case) = case.as_ref().filter(|case| case.name == name) {
                passed = Some(passed.unwrap_or(true) && case.status != TestStatus::Failed);
            }
            case.into_iter().collect()
        })?;
        if passed.is_some() {
            return passed;
        }
    }
    Some(exited_ok)
}
