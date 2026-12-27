//! PEP 768 remote-attach planning.
//!
//! Pure, side-effect-free logic for the "attach a `pdb` REPL to a running
//! Python process" command: parsing/gating the target interpreter version and
//! constructing the (possibly `sudo`-wrapped) command line to spawn in a PTY.
//! The impure parts (enumerating processes, reading `ptrace_scope`, spawning the
//! PTY) live in the app layer and call into these helpers.

use std::path::PathBuf;

/// CPython's `pdb` module, invoked with `-m`.
const PDB_MODULE: &str = "pdb";
/// `pdb`'s attach-to-pid flag (PEP 768, Python 3.14+).
const PDB_ATTACH_FLAG: &str = "-p";
/// Elevation wrapper used on both platforms when attaching to a process.
const SUDO: &str = "sudo";

/// Lowest CPython version exposing `sys.remote_exec` (PEP 768).
pub const MIN_ATTACH_VERSION: PyVersion = PyVersion {
    major: 3,
    minor: 14,
    patch: 0,
};

/// A parsed CPython version. Ordered, so `>=` comparisons work directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PyVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl PyVersion {
    /// Parse from `python --version` output (`"Python 3.14.2"`) or a bare
    /// version string (`"3.14.2"`, `"3.14"`). Pre-release suffixes on the patch
    /// component (`"3.14.0a5"`, `"3.15.0rc1"`) are tolerated: the leading digits
    /// are taken and the suffix dropped. Returns `None` if no `major.minor` can
    /// be found.
    pub fn parse(s: &str) -> Option<PyVersion> {
        // Take the first whitespace-delimited token that starts with a digit,
        // so both "Python 3.14.2" and "3.14.2" work.
        let token = s
            .split_whitespace()
            .find(|t| t.chars().next().is_some_and(|c| c.is_ascii_digit()))?;

        let mut parts = token.split('.');
        let major = leading_u32(parts.next()?)?;
        let minor = leading_u32(parts.next()?)?;
        // Patch is optional; a pre-release suffix (a/b/rc) is stripped.
        let patch = parts.next().and_then(leading_u32).unwrap_or(0);

        Some(PyVersion {
            major,
            minor,
            patch,
        })
    }

    /// True when this interpreter exposes `sys.remote_exec` and can therefore be
    /// attached to. The gate is `(major, minor) >= (3, 14)`; the patch level is
    /// not consulted (pre-release alphas are not shipped to end users).
    pub fn supports_remote_attach(&self) -> bool {
        (self.major, self.minor) >= (MIN_ATTACH_VERSION.major, MIN_ATTACH_VERSION.minor)
    }
}

/// Parse the leading run of ASCII digits in `s` as a `u32`, ignoring any
/// trailing non-digit suffix (e.g. `"0a5"` -> `0`).
fn leading_u32(s: &str) -> Option<u32> {
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Host platform, for the elevation decision. Kept explicit (rather than reading
/// `cfg!`) so the parity-critical branch is unit-testable for both targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    MacOs,
    Linux,
}

impl Platform {
    /// The platform croft is compiled for.
    pub fn current() -> Platform {
        if cfg!(target_os = "macos") {
            Platform::MacOs
        } else {
            Platform::Linux
        }
    }
}

/// Whether attaching to a same-user process requires elevation.
///
/// GOLDEN-RULE note: both platforms need elevation, so the *observable* behavior
/// (croft prompts for a password in the PTY) is identical; only the trigger
/// differs.
///
/// - **macOS**: always required. The kernel's task-port restriction blocks
///   cross-process debugging even for processes you own, with no user-facing
///   entitlement/`task_for_pid` workaround (official 3.14 howto).
/// - **Linux**: required unless Yama `ptrace_scope` is fully relaxed (`0`). A
///   `scope` of `1` (default), `2`, `3`, or an unreadable value (`None`) all
///   require elevation to be safe.
pub fn elevation_required(platform: Platform, yama_ptrace_scope: Option<u8>) -> bool {
    match platform {
        Platform::MacOs => true,
        Platform::Linux => !matches!(yama_ptrace_scope, Some(0)),
    }
}

/// Read Linux's Yama `ptrace_scope` (`/proc/sys/kernel/yama/ptrace_scope`),
/// the value [`elevation_required`] consults. Returns `None` on macOS (no such
/// file) or if the file is missing/unreadable/unparseable, which
/// [`elevation_required`] treats as "elevation needed" (the safe default).
pub fn read_yama_ptrace_scope() -> Option<u8> {
    std::fs::read_to_string("/proc/sys/kernel/yama/ptrace_scope")
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// A fully-resolved plan to attach `pdb` to a running process, ready to spawn in
/// a croft PTY.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachPlan {
    /// A CPython 3.14+ interpreter to run `-m pdb -p` (the pdb *client*).
    pub interpreter: PathBuf,
    /// Target process id.
    pub pid: u32,
    /// Wrap the command in `sudo` (see [`elevation_required`]).
    pub elevate: bool,
}

impl AttachPlan {
    /// The `(program, args)` to hand to `PtyTerminal::new_running`. When
    /// elevation is needed the program becomes `sudo` and the interpreter moves
    /// into the argument list, so the interactive `sudo` password prompt is
    /// hosted by the same PTY as the pdb session.
    pub fn command_line(&self) -> (String, Vec<String>) {
        let interp = self.interpreter.to_string_lossy().into_owned();
        let pid = self.pid.to_string();
        let pdb_args = [
            "-m".to_string(),
            PDB_MODULE.to_string(),
            PDB_ATTACH_FLAG.to_string(),
            pid,
        ];

        if self.elevate {
            let mut args = Vec::with_capacity(pdb_args.len() + 1);
            args.push(interp);
            args.extend(pdb_args);
            (SUDO.to_string(), args)
        } else {
            (interp, pdb_args.to_vec())
        }
    }
}

/// Why an attach could not be planned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachError {
    /// The target process runs a CPython older than 3.14, which has no
    /// `sys.remote_exec`, so it cannot be attached to.
    UnsupportedTarget(PyVersion),
}

/// Compose the attach decision: gate on the target's interpreter version, then
/// resolve whether the spawn must be elevated for this platform. The
/// `interpreter` is the 3.14+ CPython used to run `-m pdb -p` (the pdb client).
pub fn plan_attach(
    target_version: PyVersion,
    interpreter: PathBuf,
    pid: u32,
    platform: Platform,
    yama_ptrace_scope: Option<u8>,
) -> Result<AttachPlan, AttachError> {
    if !target_version.supports_remote_attach() {
        return Err(AttachError::UnsupportedTarget(target_version));
    }
    Ok(AttachPlan {
        interpreter,
        pid,
        elevate: elevation_required(platform, yama_ptrace_scope),
    })
}

/// Whether a process is a CPython interpreter worth offering as an attach
/// target, judged from its process name and (optional) executable path.
///
/// Matches `python`, `python3`, `python3.14`, `Python` (the macOS framework
/// name) and a venv's bare `python`, while rejecting look-alikes: a script
/// merely *named* like python (`my_python_tool`, `pythonista`) or another
/// program. The basename must equal `python` or begin with `python` followed by
/// a digit or `.`.
pub fn is_python_process(name: &str, exe: Option<&std::path::Path>) -> bool {
    let basename = exe
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    let lower = basename.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);

    if stem == "python" {
        return true;
    }
    if let Some(rest) = stem.strip_prefix("python") {
        // "python3", "python3.14" -> next char is a digit; reject "pythonista".
        return rest.starts_with(|c: char| c.is_ascii_digit());
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// Parse CPython version strings (banners, bare, 2-component, pre-release, invalid) and enforce the 3.14 PEP 768 gate.
    #[test]
    fn py_version_parse_and_attach_gate() {
        let parse_cases = [
            (
                "Python 3.14.2",
                Some(PyVersion {
                    major: 3,
                    minor: 14,
                    patch: 2,
                }),
            ),
            (
                "3.13.2",
                Some(PyVersion {
                    major: 3,
                    minor: 13,
                    patch: 2,
                }),
            ),
            (
                "3.14",
                Some(PyVersion {
                    major: 3,
                    minor: 14,
                    patch: 0,
                }),
            ),
            (
                "Python 3.14.0a5",
                Some(PyVersion {
                    major: 3,
                    minor: 14,
                    patch: 0,
                }),
            ),
            ("", None),
            ("not a version", None),
            ("python", None),
        ];
        for (input, expected) in parse_cases {
            assert_eq!(PyVersion::parse(input), expected, "parse({input:?})");
        }

        // 3.13 cannot be attached to; 3.14+ can. Proven empirically 2026-06-13.
        for (ver, expected) in [
            ("3.13.2", false),
            ("3.14.0", true),
            ("3.14.2", true),
            ("3.15.0", true),
            ("4.0.0", true),
        ] {
            assert_eq!(
                PyVersion::parse(ver).unwrap().supports_remote_attach(),
                expected,
                "supports_remote_attach({ver:?})"
            );
        }
    }

    /// Elevation is always required on macOS and on Linux unless Yama ptrace_scope is 0.
    #[test]
    fn elevation_policy_by_platform_and_ptrace_scope() {
        let cases = [
            // Regardless of any ptrace value, macOS needs root.
            (Platform::MacOs, None, true),
            (Platform::MacOs, Some(0), true),
            (Platform::MacOs, Some(1), true),
            // Linux follows Yama ptrace_scope (0 = relaxed; unreadable = safe).
            (Platform::Linux, Some(0), false),
            (Platform::Linux, Some(1), true),
            (Platform::Linux, Some(2), true),
            (Platform::Linux, Some(3), true),
            (Platform::Linux, None, true),
        ];
        for (platform, scope, expected) in cases {
            assert_eq!(
                elevation_required(platform, scope),
                expected,
                "elevation_required({platform:?}, {scope:?})"
            );
        }
    }

    /// Planning an attach gates on 3.14+, applies platform elevation, and wraps elevated spawns in sudo.
    #[test]
    fn plan_attach_and_command_line() {
        let old = PyVersion::parse("3.13.2").unwrap();
        let err = plan_attach(
            old,
            PathBuf::from("/x/python3.14"),
            7,
            Platform::Linux,
            Some(0),
        )
        .unwrap_err();
        assert_eq!(err, AttachError::UnsupportedTarget(old));

        let v = PyVersion::parse("3.14.2").unwrap();
        let elevated = plan_attach(
            v,
            PathBuf::from("/opt/py/python3.14"),
            99,
            Platform::MacOs,
            None,
        )
        .unwrap();
        assert!(elevated.elevate);
        assert_eq!(elevated.pid, 99);
        let (program, args) = elevated.command_line();
        assert_eq!(program, "sudo");
        assert_eq!(args, ["/opt/py/python3.14", "-m", "pdb", "-p", "99"]);

        let direct = plan_attach(
            v,
            PathBuf::from("/usr/bin/python3.14"),
            4242,
            Platform::Linux,
            Some(0),
        )
        .unwrap();
        assert!(!direct.elevate);
        let (program, args) = direct.command_line();
        assert_eq!(program, "/usr/bin/python3.14");
        assert_eq!(args, ["-m", "pdb", "-p", "4242"]);
    }

    /// Recognize CPython executables (including macOS framework and path overrides) while rejecting look-alikes.
    #[test]
    fn python_process_matching() {
        let cases = [
            ("python", None, true),
            ("python3", None, true),
            ("python3.14", None, true),
            ("Python", None, true), // macOS framework name
            // Path basename wins over the (possibly generic) process name.
            (
                "Python",
                Some("/Library/Frameworks/Python.framework/.../Python"),
                true,
            ),
            ("anything", Some("/usr/bin/python3.14"), true),
            ("pythonista", None, false),
            ("my_python_tool", None, false),
            ("node", None, false),
            ("python", Some("/usr/bin/node"), false),
        ];
        for (name, exe, expected) in cases {
            assert_eq!(
                is_python_process(name, exe.map(Path::new)),
                expected,
                "is_python_process({name:?}, {exe:?})"
            );
        }
    }
}
