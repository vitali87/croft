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
