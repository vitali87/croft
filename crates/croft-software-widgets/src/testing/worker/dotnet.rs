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

/// Run the one test `name`. The filter can take in more than that test, so
/// how the run went is that test's own outcome where it reported one.
pub(super) fn run_dotnet_case(tx: &EpochTx, root: &Path, name: &str) -> Option<bool> {
    let args = crate::testing::dotnet::one_args(name, crate::testing::dotnet::uses_nunit(root));
    run_dotnet_case_cmd(tx, dotnet_cmd(root, &args), name)
}

pub(super) fn run_dotnet_case_cmd(tx: &EpochTx, cmd: Command, name: &str) -> Option<bool> {
    let mut passed = None;
    let exited_ok = run_streaming(tx, cmd, |line| {
        let case = crate::testing::dotnet::parse_result_line(line);
        if let Some(case) = case.as_ref().filter(|case| case.name == name) {
            passed = Some(passed.unwrap_or(true) && case.status != TestStatus::Failed);
        }
        case.into_iter().collect()
    })?;
    Some(passed.unwrap_or(exited_ok))
}
