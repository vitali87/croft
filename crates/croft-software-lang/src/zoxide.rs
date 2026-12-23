//! zoxide integration for the Explorer "jump" popup (Cmd+Z).
//!
//! croft delegates all directory ranking to the `zoxide` binary rather
//! than parsing its database: `zoxide query -l <tokens>` returns the
//! frecency-ranked matches, exactly the algorithm the user already gets
//! from `j <tokens>` in the shell (their init is `zoxide init zsh --cmd j`).
//!
//! GOLDEN RULE — identical local/remote: croft runs *on* the host (the
//! user's Mac locally, a Linux box under the remote-launch flow), so we
//! invoke whichever `zoxide` lives on that host and read that host's own
//! frecency database. The same code path serves both platforms, and the
//! database naturally stays consistent with the terminal pane's own
//! zoxide `chpwd` hook (the `cd` croft writes to the PTY bumps the score).
//!
//! croft never installs zoxide on its own (#926). Launching croft fetches
//! and runs nothing: when the binary is missing, the popup says so, shows
//! the pinned release or Termux command and the rc file it would edit,
//! and asks `[y/N]`. Only a `y` starts `install_in_background`. The last
//! failure for that release and architecture survives restarts. Only
//! another `y` retries it.
//!
//! The same consented step also wires zoxide's shell hook into the host's
//! shell rc (`~/.zshrc` / `~/.bashrc`) so the terminal pane's `j` command
//! and the popup share one populated database — without it a fresh remote
//! has the binary but an empty database that no `cd` ever feeds, the exact
//! local/remote divergence the GOLDEN RULE forbids. The write is idempotent:
//! it is skipped whenever the rc already contains a `zoxide init` line (the
//! user's own, or one croft wrote before). Where zoxide was already
//! installed, by hand or a package manager, the popup offers the hook alone
//! while its list is empty, and only a `y` writes it.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::lsp::log_file;

mod installer;

pub use installer::available as install_available;

/// The release and destination or exact Termux command shown before
/// consent. Unsupported targets can use their system package manager.
pub fn install_offer(termux: bool) -> Option<String> {
    installer::offer(termux)
}

/// Read a recorded failure only when the popup discovers that zoxide
/// is missing. Starting croft never triggers an install or a retry.
pub fn restore_install_failure(termux: bool) {
    if install_state() == InstallState::Idle
        && let Some(home) = std::env::var_os("HOME")
        && let Some(reason) = installer::previous_failure(Path::new(&home), termux)
    {
        set_outcome(reason);
        set_install_state(InstallState::Failed);
    }
}

/// Lifecycle of the install the user asked for from the Cmd+Z popup,
/// surfaced there so its "unavailable" message can tell the truth: `Idle`
/// until the user says `y`, `Running` while the installer is working,
/// `Failed` once the attempt is over and the binary still cannot be found,
/// `Done` when the binary resolves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallState {
    Idle = 0,
    Running = 1,
    Done = 2,
    Failed = 3,
}

static INSTALL_STATE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn set_install_state(state: InstallState) {
    // Release/Acquire: whoever reads `Failed` also reads the `OUTCOME`
    // written just before it.
    INSTALL_STATE.store(state as u8, std::sync::atomic::Ordering::Release);
}

/// Current install lifecycle, readable from the render path (one atomic
/// load).
pub fn install_state() -> InstallState {
    match INSTALL_STATE.load(std::sync::atomic::Ordering::Acquire) {
        1 => InstallState::Running,
        2 => InstallState::Done,
        3 => InstallState::Failed,
        _ => InstallState::Idle,
    }
}

/// What the last finished install attempt came to, in words for the popup
/// and status bar: why it failed, or which rc file got the shell hook.
static OUTCOME: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

fn set_outcome(outcome: String) {
    if let Ok(mut slot) = OUTCOME.lock() {
        *slot = Some(outcome);
    }
}

/// The last finished attempt's outcome (see [`OUTCOME`]); `None` before the
/// user has asked for an install.
pub fn install_outcome() -> Option<String> {
    OUTCOME.lock().ok().and_then(|slot| slot.clone())
}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    /// Installs requested on this thread. Under `cfg(test)`
    /// [`install_in_background`] only counts here: a test must never fetch
    /// and run the real installer.
    static INSTALL_REQUESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many installs this test thread has asked for.
#[cfg(any(test, feature = "test-hooks"))]
pub fn install_requests() -> usize {
    INSTALL_REQUESTS.with(|n| n.get())
}

/// The `--cmd` name croft wires into the shell, matching the Cmd+Z popup it
/// mirrors: the jump command is `j` (and the interactive `ji`), not the
/// default `z`/`zi`. Kept in sync with the popup's intent in this module.
const ZOXIDE_CMD: &str = "j";

/// Sentinels bracketing the block croft appends to the shell rc, so a prior
/// launch's block is recognisable and never duplicated.
const INIT_MARKER_START: &str = "# >>> croft zoxide (managed) >>>";
const INIT_MARKER_END: &str = "# <<< croft zoxide (managed) <<<";

/// Substring whose presence in an rc file means zoxide is already wired —
/// by the user themselves or by a previous croft run — so croft must not
/// append again. Matches every `zoxide init <shell> …` form.
const INIT_SENTINEL: &str = "zoxide init";

/// Probe the managed copy, older installs and common system locations
/// after PATH, which won't include a newly installed binary yet.
fn fallback_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(home) = std::env::var_os("HOME") {
        paths.push(PathBuf::from(&home).join(".croft/bin/zoxide"));
        paths.push(
            PathBuf::from(&home)
                .join(".local")
                .join("bin")
                .join("zoxide"),
        );
    }
    paths.push(PathBuf::from("/opt/homebrew/bin/zoxide"));
    paths.push(PathBuf::from("/usr/local/bin/zoxide"));
    paths.push(PathBuf::from("/usr/bin/zoxide"));
    paths
}

/// True when `candidate --version` runs and exits zero.
fn probe(candidate: &PathBuf) -> bool {
    Command::new(candidate)
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Resolve an invocable `zoxide`: first the bare name (so a `PATH` install
/// wins), then the absolute fallbacks. `None` means zoxide is not
/// installed on this host.
pub fn binary() -> Option<PathBuf> {
    let on_path = PathBuf::from("zoxide");
    if probe(&on_path) {
        return Some(on_path);
    }
    fallback_paths()
        .into_iter()
        .find(|p| p.exists() && probe(p))
}

/// Build the `zoxide query` argument vector for `needle`. Whitespace
/// splits the needle into independent keyword tokens, mirroring how the
/// shell `j a b` passes multiple keywords that zoxide subsequence-matches
/// against the path. An empty / whitespace needle yields `query -l`,
/// which lists every entry by score.
fn query_args(needle: &str) -> Vec<String> {
    let mut args = vec![String::from("query"), String::from("-l")];
    args.extend(needle.split_whitespace().map(String::from));
    args
}

/// Parse `zoxide query -l` stdout into directory paths, dropping blank
/// lines. zoxide prints one absolute path per line, best-ranked first.
pub fn parse_query_output(stdout: &str) -> Vec<PathBuf> {
    stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Run `zoxide query -l <needle>` and return the ranked matches.
///
/// `None` => the binary could not be found or spawned (unavailable on
/// this host). `Some(vec)` => zoxide ran; the vec is its ranked output,
/// which is legitimately empty when nothing matches (zoxide exits
/// non-zero on no-match, so a non-zero status is NOT treated as failure).
pub fn query(needle: &str) -> Option<Vec<PathBuf>> {
    let bin = binary()?;
    let output = Command::new(bin).args(query_args(needle)).output().ok()?;
    Some(parse_query_output(&String::from_utf8_lossy(&output.stdout)))
}

/// Optimal-string-alignment (restricted Damerau-Levenshtein) distance of
/// `pattern` against `text`, but with a *free* text prefix and suffix so
/// `pattern` is matched as an approximate *substring* of `text`. A single
/// adjacent transposition costs 1 edit, which is the whole point: it is
/// what recovers a typo like `spilt` against the `split` inside
/// `pr-split`, something plain subsequence matching (zoxide's own
/// algorithm, fzf, croft's Cmd+P matcher) can never do because a
/// transposition reorders characters.
///
/// `pattern`/`text` are expected pre-lowercased by the caller.
fn osa_substring_distance(pattern: &[char], text: &[char]) -> usize {
    let n = pattern.len();
    let m = text.len();
    if n == 0 {
        return 0;
    }
    // d[i][j] = best edits to match pattern[..i] ending anywhere within
    // text[..j]. Row 0 is all-zero (skipping any text prefix is free);
    // column 0 is i (the pattern char has no text to match against).
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for i in 1..=n {
        for j in 1..=m {
            let cost = usize::from(pattern[i - 1] != text[j - 1]);
            let mut best = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i >= 2 && j >= 2 && pattern[i - 1] == text[j - 2] && pattern[i - 2] == text[j - 1] {
                best = best.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = best;
        }
    }
    // Free text suffix: the match may end at any column of the last row.
    d[n].iter().copied().min().unwrap_or(n)
}

/// Maximum edit distance tolerated for a needle of `len` characters. Kept
/// deliberately tight (≈ one edit per three chars, never more than three)
/// so this *fallback* surfaces genuine typos without flooding the popup
/// with loosely-related directories.
fn fuzzy_threshold(len: usize) -> usize {
    (len / 3).clamp(1, 3)
}

/// The basename used for fuzzy matching: the final path component,
/// lowercased into a `char` vector. zoxide matches its last keyword
/// against the final component, so the fallback mirrors that — fuzzing the
/// whole absolute path would let the long shared prefix dominate the score.
fn basename_chars(path: &std::path::Path) -> Vec<char> {
    path.file_name()
        .map(|n| n.to_string_lossy().to_lowercase().chars().collect())
        .unwrap_or_default()
}

/// Typo-tolerant fallback ranking over the cached zoxide database `dirs`
/// (already in frecency order). Used only when the strict `query` returns
/// no matches: the last whitespace token of `needle` is matched against
/// each directory's basename with `osa_substring_distance`, entries within
/// `fuzzy_threshold` are kept, and the survivors are sorted by edit
/// distance ascending, breaking ties by the original frecency order so the
/// most-used directory wins an equal-distance tie.
pub fn fuzzy_rank(needle: &str, dirs: &[PathBuf]) -> Vec<PathBuf> {
    let Some(token) = needle.split_whitespace().last() else {
        return Vec::new();
    };
    let pattern: Vec<char> = token.to_lowercase().chars().collect();
    let threshold = fuzzy_threshold(pattern.len());
    let mut scored: Vec<(usize, usize, PathBuf)> = dirs
        .iter()
        .enumerate()
        .filter_map(|(rank, path)| {
            let dist = osa_substring_distance(&pattern, &basename_chars(path));
            (dist <= threshold).then(|| (dist, rank, path.clone()))
        })
        .collect();
    scored.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, path)| path).collect()
}

/// Normalise a `$SHELL` path to the shell name croft knows how to wire,
/// or `None` for anything else (we never guess an rc layout for an
/// unfamiliar shell). Only `zsh` and `bash` are supported — the two shells
/// croft actually launches (zsh on the Mac, bash on the Linux remote).
fn supported_shell(shell_path: &str) -> Option<&'static str> {
    let base = Path::new(shell_path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(shell_path);
    match base {
        "zsh" => Some("zsh"),
        "bash" => Some("bash"),
        _ => None,
    }
}

/// The rc file croft appends the init block to for a (already validated)
/// shell. bash targets `~/.bashrc` (zoxide's documented target; the login
/// shell reaches it via `~/.profile` sourcing `~/.bashrc`), zsh targets
/// `~/.zshrc` (sourced for every interactive zsh).
fn rc_file_name(shell: &str) -> &'static str {
    match shell {
        "zsh" => ".zshrc",
        _ => ".bashrc",
    }
}

/// The rc file an install would wire the hook into for `shell_path` (a
/// `$SHELL` value), as the user would type it (`~/.bashrc`); `None` when the
/// shell is unset or unsupported, so no rc file would be touched.
fn rc_hint(shell_path: Option<&str>) -> Option<String> {
    supported_shell(shell_path?).map(|shell| format!("~/{}", rc_file_name(shell)))
}

/// [`rc_hint`] for this process's `$SHELL`: what the popup's install offer
/// names before the user agrees to anything.
pub fn shell_rc_hint() -> Option<String> {
    rc_hint(std::env::var("SHELL").ok().as_deref())
}

/// The rc file to offer zoxide's shell hook to when zoxide is already
/// installed but that rc has no `zoxide init` line (#926): the hook no
/// longer goes in at launch, and without it no terminal `cd` reaches the
/// jump list. `None` for an unsupported shell, an unknown `$HOME`, or an rc
/// that has a hook already.
fn missing_hook_rc(shell_path: Option<&str>, home: Option<&Path>) -> Option<String> {
    let shell = supported_shell(shell_path?)?;
    let existing = std::fs::read_to_string(home?.join(rc_file_name(shell))).unwrap_or_default();
    pending_init_block(shell, &existing)?;
    rc_hint(shell_path)
}

/// [`missing_hook_rc`] for this process's `$SHELL` and `$HOME`.
pub fn shell_hook_missing() -> Option<String> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    missing_hook_rc(std::env::var("SHELL").ok().as_deref(), home.as_deref())
}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    /// Hook additions requested on this thread. Under `cfg(test)`
    /// [`add_shell_hook`] only counts here: a test must never edit the
    /// user's rc.
    static HOOK_REQUESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many hook additions this test thread has asked for.
#[cfg(any(test, feature = "test-hooks"))]
pub fn hook_requests() -> usize {
    HOOK_REQUESTS.with(|n| n.get())
}

/// Add zoxide's shell hook to the rc, on the user's `y` to the jump popup's
/// hook offer (#926). Returns the rc file (`~/.bashrc`) when it was written.
pub fn add_shell_hook() -> Option<String> {
    #[cfg(any(test, feature = "test-hooks"))]
    HOOK_REQUESTS.with(|n| n.set(n.get() + 1));
    if crate::in_test_harness() {
        return None;
    }
    ensure_shell_init()
}

/// Preserve any working PATH install. A shell starting after a managed
/// install may need the new directory or the older ~/.local/bin fallback.
fn init_block(shell: &str) -> String {
    format!(
        r#"
{INIT_MARKER_START}
if ! command -v zoxide >/dev/null 2>&1; then
    if [ -x "$HOME/.croft/bin/zoxide" ]; then
        export PATH="$HOME/.croft/bin:$PATH"
    else
        export PATH="$HOME/.local/bin:$PATH"
    fi
fi
eval "$(zoxide init {shell} --cmd {ZOXIDE_CMD})"
{INIT_MARKER_END}
"#
    )
}

/// Decide what (if anything) to append to an rc file whose current contents
/// are `existing`. `None` means already wired — the rc contains a
/// `zoxide init` line, whether the user's own or a prior croft block — so
/// croft leaves it untouched. This is the idempotency guard that keeps
/// repeated launches from duplicating the block.
fn pending_init_block(shell: &str, existing: &str) -> Option<String> {
    if existing.contains(INIT_SENTINEL) {
        return None;
    }
    Some(init_block(shell))
}

/// Replace an older croft-managed hook block in `existing` with the current
/// [`init_block`], keeping everything outside the markers untouched (#926).
/// Returns `None` when no croft-managed block is present (preserving
/// user-written hooks) or when the managed block is already up to date.
fn updated_managed_init_rc(shell: &str, existing: &str) -> Option<String> {
    let start = existing.find(INIT_MARKER_START)?;
    let rest = &existing[start..];
    let end = start + rest.find(INIT_MARKER_END)? + INIT_MARKER_END.len();
    let desired = init_block(shell);
    let desired = desired.trim();
    if &existing[start..end] == desired {
        return None;
    }
    Some(format!(
        "{}{desired}{}",
        &existing[..start],
        &existing[end..]
    ))
}

/// Wire zoxide's shell hook into the host's shell rc so the terminal `j`
/// command and the Cmd+Z popup share one database. Best-effort and
/// idempotent: resolves `$SHELL`/`$HOME`, skips unsupported shells, updates
/// an older croft-managed block in place, and otherwise appends only when no
/// `zoxide init` line is already present. Returns the rc file (`~/.bashrc`)
/// when it wrote the block, so the user is told.
fn ensure_shell_init() -> Option<String> {
    let Ok(shell_path) = std::env::var("SHELL") else {
        log_file::log("zoxide: $SHELL unset, skipping shell-init wiring");
        return None;
    };
    let Some(shell) = supported_shell(&shell_path) else {
        log_file::log(&format!(
            "zoxide: unsupported shell {shell_path:?}, skipping shell-init wiring"
        ));
        return None;
    };
    let Some(home) = std::env::var_os("HOME") else {
        log_file::log("zoxide: $HOME unset, skipping shell-init wiring");
        return None;
    };
    let rc = PathBuf::from(home).join(rc_file_name(shell));
    let existing = std::fs::read_to_string(&rc).unwrap_or_default();
    if let Some(updated) = updated_managed_init_rc(shell, &existing) {
        match std::fs::write(&rc, updated.as_bytes()) {
            Ok(()) => {
                log_file::log(&format!(
                    "zoxide: updated managed `{ZOXIDE_CMD}` shell init in {rc:?}"
                ));
                return rc_hint(Some(&shell_path));
            }
            Err(e) => log_file::log(&format!(
                "zoxide: failed to update managed init in {rc:?}: {e}"
            )),
        }
        return None;
    }
    let block = pending_init_block(shell, &existing)?;
    match std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&rc)
    {
        Ok(mut f) => match f.write_all(block.as_bytes()) {
            Ok(()) => {
                log_file::log(&format!(
                    "zoxide: wired `{ZOXIDE_CMD}` shell init into {rc:?}"
                ));
                return rc_hint(Some(&shell_path));
            }
            Err(e) => log_file::log(&format!("zoxide: failed to append init to {rc:?}: {e}")),
        },
        Err(e) => log_file::log(&format!(
            "zoxide: could not open {rc:?} for init wiring: {e}"
        )),
    }
    None
}

/// Why a failed installer run failed, in one line: the last non-blank line
/// of pkg stderr, or its exit status if it wrote no message.
fn failure_reason(stderr: &str, status: &str) -> String {
    stderr
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .map_or_else(
            || format!("the installer exited with {status}"),
            String::from,
        )
}

/// Install zoxide on a detached thread, then wire the shell hook. Called
/// only when the user answers `y` to the jump popup's offer: croft never
/// fetches or runs an installer, or edits a shell rc, on its own (#926).
/// One attempt at a time; the outcome is recorded before the state flips,
/// so whoever sees `Failed` also finds the reason.
pub fn install_in_background() {
    #[cfg(any(test, feature = "test-hooks"))]
    INSTALL_REQUESTS.with(|n| n.set(n.get() + 1));
    let running = InstallState::Running as u8;
    if crate::in_test_harness()
        || INSTALL_STATE.swap(running, std::sync::atomic::Ordering::Relaxed) == running
    {
        return;
    }
    std::thread::spawn(|| {
        let termux = crate::paths::detect_termux();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        if let Err(error) = installer::install(termux, home.as_deref()) {
            let reason = format!("{error:#}");
            log_file::log(&format!("zoxide: install failed: {reason}"));
            if let Some(home) = home {
                installer::remember_failure(&home, termux, Some(&reason));
            }
            set_outcome(reason);
            set_install_state(InstallState::Failed);
            return;
        }
        if let Some(home) = home {
            installer::remember_failure(&home, termux, None);
        }
        let outcome = match ensure_shell_init() {
            Some(rc) => format!(
                "zoxide installed, added its `{ZOXIDE_CMD}` hook to {rc} between the \"{INIT_MARKER_START}\" markers"
            ),
            None => String::from("zoxide installed"),
        };
        log_file::log(&outcome);
        set_outcome(outcome);
        set_install_state(InstallState::Done);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tokenizes query needles for `zoxide query -l` and parses ranked path lines while
    /// ignoring blank lines.
    #[test]
    fn query_args_and_output_parsing() {
        assert_eq!(
            query_args("foo bar"),
            ["query", "-l", "foo", "bar"],
            "multi-word needles must become separate zoxide keyword args, mirroring `j foo bar`"
        );
        assert_eq!(
            query_args("   "),
            ["query", "-l"],
            "a blank needle must yield `query -l` so the popup opens on the full frecency list"
        );

        let out = "/Users/v/Documents/croft\n/Users/v/Documents\n\n/Users/v/.ssh\n";
        assert_eq!(
            parse_query_output(out),
            [
                PathBuf::from("/Users/v/Documents/croft"),
                PathBuf::from("/Users/v/Documents"),
                PathBuf::from("/Users/v/.ssh"),
            ],
            "blank lines must be dropped and zoxide's best-first order preserved"
        );
        assert!(parse_query_output("").is_empty());
        assert!(parse_query_output("\n  \n").is_empty());
    }

    /// Computes OSA substring distance (single-edit adjacent transpositions with free
    /// prefix/suffix) and tight clamped edit-distance thresholds.
    #[test]
    fn osa_distance_and_fuzzy_threshold() {
        for (label, pat, txt, expected) in [
            ("adjacent swap", "spilt", "split", 1),
            ("swap inside basename", "spilt", "pr-split", 1),
            ("exact substring", "split", "pr-split", 0),
            ("empty pattern", "", "pr-split", 0),
        ] {
            let p: Vec<char> = pat.chars().collect();
            let t: Vec<char> = txt.chars().collect();
            assert_eq!(osa_substring_distance(&p, &t), expected, "{label}");
        }

        for (len, expected) in [(0, 1), (5, 1), (9, 3), (30, 3)] {
            assert_eq!(fuzzy_threshold(len), expected, "threshold({len})");
        }
    }

    /// Recovers transposed typos against the final whitespace token, filters unrelated
    /// directories, and sorts matches by edit distance then original frecency order.
    #[test]
    fn fuzzy_rank_recovers_typos_and_breaks_ties_by_frecency() {
        let dirs = [
            PathBuf::from("/home/u/documents"),
            PathBuf::from("/home/u/pr-split"),
            PathBuf::from("/home/u/node_modules"),
        ];
        assert_eq!(
            fuzzy_rank("spilt", &dirs),
            [PathBuf::from("/home/u/pr-split")],
            "the transposed needle must surface pr-split and only pr-split"
        );
        assert_eq!(
            fuzzy_rank("pr spilt", &dirs[1..2]),
            [PathBuf::from("/home/u/pr-split")],
            "only the last whitespace token drives basename matching"
        );
        assert!(fuzzy_rank("   ", &dirs).is_empty());

        let tied = [
            PathBuf::from("/a/docs"),       // rank 0, dist 0
            PathBuf::from("/b/my-docs"),    // rank 1, dist 0
            PathBuf::from("/c/dosc-stuff"), // rank 2, dist 1
            PathBuf::from("/d/unrelated"),  // dropped
        ];
        assert_eq!(
            fuzzy_rank("docs", &tied),
            [
                PathBuf::from("/a/docs"),
                PathBuf::from("/b/my-docs"),
                PathBuf::from("/c/dosc-stuff"),
            ],
            "distance ascending, frecency order breaking equal-distance ties"
        );
    }

    /// Resolves supported shells (`bash`/`zsh`), conventional rc files, hints, and
    /// detects when a supported shell's rc still lacks a `zoxide init` line (#926).
    #[test]
    fn shell_rc_resolution_and_missing_hook_detection() {
        for (path, expected) in [
            ("/bin/zsh", Some("zsh")),
            ("/usr/bin/bash", Some("bash")),
            ("/opt/homebrew/bin/zsh", Some("zsh")),
            ("/usr/bin/fish", None),
            ("/bin/sh", None),
        ] {
            assert_eq!(supported_shell(path), expected, "shell {path}");
        }
        assert_eq!(rc_file_name("zsh"), ".zshrc");
        assert_eq!(rc_file_name("bash"), ".bashrc");

        for (shell, expected) in [
            (Some("/bin/bash"), Some("~/.bashrc")),
            (Some("/bin/zsh"), Some("~/.zshrc")),
            (Some("/usr/bin/fish"), None),
            (None, None),
        ] {
            assert_eq!(rc_hint(shell).as_deref(), expected, "rc_hint({shell:?})");
        }

        let tmp = tempfile::tempdir().unwrap();
        let (home, rc) = (Some(tmp.path()), tmp.path().join(".bashrc"));
        assert_eq!(
            missing_hook_rc(Some("/bin/bash"), home).as_deref(),
            Some("~/.bashrc"),
            "no rc yet"
        );
        std::fs::write(&rc, "alias ll='ls -la'\n").unwrap();
        assert_eq!(
            missing_hook_rc(Some("/bin/bash"), home).as_deref(),
            Some("~/.bashrc")
        );
        std::fs::write(&rc, "eval \"$(zoxide init bash)\"\n").unwrap();
        assert_eq!(
            missing_hook_rc(Some("/bin/bash"), home),
            None,
            "hooked already"
        );
        assert_eq!(missing_hook_rc(Some("/usr/bin/fish"), home), None);
        assert_eq!(missing_hook_rc(None, home), None);
        assert_eq!(missing_hook_rc(Some("/bin/bash"), None), None);
    }

    /// Generates the managed `j` hook block with PATH prepend and markers, and suppresses
    /// duplicate appends for both user-wired and croft-managed rc contents.
    #[test]
    fn init_block_and_idempotent_pending_guard() {
        let bash = init_block("bash");
        assert!(bash.contains(r#"export PATH="$HOME/.croft/bin:$PATH""#));
        assert!(
            bash.contains("zoxide init bash --cmd j"),
            "must install the cd-hook and rename the command to `j`"
        );
        assert!(
            bash.contains("export PATH=\"$HOME/.local/bin:$PATH\""),
            "must put the croft-installed binary on PATH before the eval"
        );
        assert!(bash.contains(INIT_MARKER_START) && bash.contains(INIT_MARKER_END));
        assert!(
            bash.starts_with('\n'),
            "a leading blank line keeps the block off the end of existing content"
        );
        assert!(init_block("zsh").contains("zoxide init zsh --cmd j"));

        let pending = pending_init_block("bash", "# my bashrc\nalias ll='ls -la'\n");
        assert!(pending.is_some_and(|b| b.contains("zoxide init bash --cmd j")));
        assert_eq!(
            pending_init_block("zsh", "eval \"$(zoxide init zsh --cmd j)\"\n"),
            None,
            "an existing user `zoxide init` line must suppress croft's block"
        );
        assert_eq!(
            pending_init_block("bash", &bash),
            None,
            "croft's own block must suppress a second append"
        );

        let legacy = format!(
            "alias ll='ls -la'\n\n{INIT_MARKER_START}\nexport PATH=\"$HOME/.local/bin:$PATH\"\neval \"$(zoxide init bash --cmd {ZOXIDE_CMD})\"\n{INIT_MARKER_END}\nexport KEEP=1\n"
        );
        let upgraded = updated_managed_init_rc("bash", &legacy)
            .expect("legacy croft-managed hook must be upgraded in place");
        assert!(upgraded.starts_with("alias ll='ls -la'\n\n"));
        assert!(upgraded.ends_with("\nexport KEEP=1\n"));
        assert!(upgraded.contains(r#"export PATH="$HOME/.croft/bin:$PATH""#));
        assert_eq!(
            updated_managed_init_rc("bash", &upgraded),
            None,
            "upgraded managed hook must be idempotent"
        );
        assert_eq!(
            updated_managed_init_rc("zsh", "eval \"$(zoxide init zsh --cmd j)\"\n"),
            None,
            "user-written zoxide hooks must remain untouched"
        );
    }

    /// Selects the Termux `pkg` route and extracts the last
    /// non-blank stderr line (or exit status fallback) when installation fails (#926).
    #[test]
    fn installer_script_and_failure_reason() {
        assert_eq!(
            install_offer(true).as_deref(),
            Some("y runs: pkg install -y zoxide")
        );

        let stderr = "info: downloading\n\
                      Error: zoxide has not yet been packaged for your architecture (x86_64-unknown-linux-musl)\n\n";
        assert_eq!(
            failure_reason(stderr, "exit status: 1"),
            "Error: zoxide has not yet been packaged for your architecture (x86_64-unknown-linux-musl)"
        );
        assert_eq!(
            failure_reason(" \n", "exit status: 127"),
            "the installer exited with exit status: 127",
            "a silent failure still says how it ended"
        );
    }
}
