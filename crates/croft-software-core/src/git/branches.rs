//! Branches: the default branch, local and remote branches listed, and switching to,
//! tracking, creating, renaming, deleting, merging and rebasing them.

use super::*;

/// The branch HEAD is on, or `None` when detached.
///
/// `--quiet` so a detached HEAD is an empty result rather than an error the
/// caller has to distinguish from a failure.
pub fn current_branch(root: &Path) -> Option<String> {
    if let Some(branch) = native::current_branch(root) {
        return branch;
    }
    let out = run_git(root, &["symbolic-ref", "--quiet", "--short", "HEAD"]).ok()?;
    let name = out.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Repo's default branch name. Tries `origin/HEAD` first (set by
/// `git clone` / `git remote set-head -a origin`), then falls back to
/// common local names (`main`, `master`, `develop`, `trunk`) by checking
/// `git rev-parse --verify <name>`. Returns `Err` when none resolves so
/// the caller can surface the precise failure instead of guessing.
pub fn default_branch(root: &Path) -> Result<String, String> {
    if let Some(branch) = native::default_branch(root) {
        return Ok(branch);
    }
    let path_str = root
        .to_str()
        .ok_or_else(|| "non-utf8 workspace path".to_string())?;
    if let Ok(out) = Git::new()
        .at(path_str)
        .args(["symbolic-ref", "--short", "refs/remotes/origin/HEAD"])
        .into_command()
        .output()
        && out.status.success()
    {
        let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if let Some(short) = raw.strip_prefix("origin/") {
            if !short.is_empty() {
                return Ok(short.to_string());
            }
        } else if !raw.is_empty() {
            return Ok(raw);
        }
    }
    for candidate in ["main", "master", "develop", "trunk"] {
        let out = Git::new()
            .at(path_str)
            .args(["rev-parse", "--verify", "--quiet", candidate])
            .into_command()
            .output();
        if let Ok(o) = out
            && o.status.success()
        {
            return Ok(candidate.to_string());
        }
    }
    Err(
        "Could not resolve a default branch (tried origin/HEAD, main, master, develop, trunk)"
            .to_string(),
    )
}

/// A single branch the Checkout/Create picker can offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchInfo {
    /// What the user sees: the local branch name, or `origin/foo` for a
    /// remote-tracking branch.
    pub display: String,
    /// The branch's own name: the local name, or a remote branch's name
    /// without its remote (`feat` for `upstream/feat`). Used when creating a
    /// local tracking branch. Existing-ref actions use `track` for remotes.
    pub checkout_name: String,
    /// True for the branch currently checked out (marked in the picker,
    /// never offered as a checkout target).
    pub is_current: bool,
    /// True for `origin/…` remote-tracking branches, listed below locals.
    pub is_remote: bool,
    /// For a remote-tracking branch, the ref to check out with `git switch
    /// --track` (`upstream/feat`), so the local branch tracks the remote
    /// the user picked. `git switch feat` refuses a name two remotes carry
    /// (#1445). `None` for a local branch.
    pub track: Option<String>,
}

/// List branches for the Checkout picker: local branches first (most
/// recently committed on top, the current one flagged), then remote-only
/// branches whose name has no local counterpart. Remote rows carry their
/// remote ref in `track`, so selecting `upstream/foo` runs `git switch
/// --track upstream/foo` and the new local branch tracks that remote.
pub fn list_branches(root: &Path) -> Result<Vec<BranchInfo>, String> {
    branch_choices(root, false)
}

/// Merge, rebase and create-from need the fetched tip even when the
/// local copy has the same short name. Prefer the checked-out branch's
/// upstream over a stale local branch with a similar name (#988).
pub fn list_branch_bases(root: &Path) -> Result<Vec<BranchInfo>, String> {
    branch_choices(root, true)
}

fn branch_choices(root: &Path, bases: bool) -> Result<Vec<BranchInfo>, String> {
    let locals_raw = run_git(
        root,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname:lstrip=2)%09%(HEAD)%09%(upstream)",
            "refs/heads",
        ],
    )
    .map_err(|e| e.to_string())?;
    let mut upstream = None;
    let mut branches: Vec<BranchInfo> = Vec::new();
    let mut local_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    for line in locals_raw.lines() {
        let mut parts = line.split('\t');
        let Some(name) = parts.next() else { continue };
        if name.is_empty() {
            continue;
        }
        let is_current = parts.next().map(|m| m.trim() == "*").unwrap_or(false);
        if is_current && bases {
            upstream = parts.next().and_then(|r| r.strip_prefix("refs/remotes/"));
        }
        local_names.insert(name.to_string());
        branches.push(BranchInfo {
            display: name.to_string(),
            checkout_name: name.to_string(),
            is_current,
            is_remote: false,
            track: None,
        });
    }
    let remotes_raw = run_git(
        root,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname)%09%(symref)",
            "refs/remotes",
        ],
    )
    .unwrap_or_default();
    // Longest first, so `my/fork/x` splits at the `my/fork` remote and not
    // at a `my` one; splitting at the first `/` broke a remote named with
    // one (#1445).
    let mut remotes: Vec<String> = run_git(root, &["remote"])
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    remotes.sort_by_key(|r| std::cmp::Reverse(r.len()));
    for line in remotes_raw.lines() {
        let (refname, symref) = line.split_once('\t').unwrap_or((line, ""));
        // `refs/remotes/origin/HEAD` is a pointer to a branch, not one: git
        // shortens it to plain `origin`, which the old `/HEAD` check missed.
        let Some(full) = refname.strip_prefix("refs/remotes/") else {
            continue;
        };
        if full.is_empty() || !symref.is_empty() || full.ends_with("/HEAD") {
            continue;
        }
        let short = remotes
            .iter()
            .find_map(|r| full.strip_prefix(r.as_str())?.strip_prefix('/'))
            .or_else(|| full.split_once('/').map(|(_, s)| s))
            .unwrap_or(full);
        if !bases && local_names.contains(short) {
            continue;
        }
        branches.push(BranchInfo {
            display: full.to_string(),
            checkout_name: short.to_string(),
            is_current: false,
            is_remote: true,
            track: Some(full.to_string()),
        });
    }
    if let Some(upstream) = upstream
        && let Some(i) = branches
            .iter()
            .position(|b| b.track.as_deref() == Some(upstream))
    {
        branches[..=i].rotate_right(1);
    }
    Ok(branches)
}

/// Git's messages in English, whatever the user's locale (#925): a
/// refusal to switch is told apart by its text
/// ([`local_changes_block_switch`]), which a translated git words otherwise.
/// `LANGUAGE` picks gettext's catalog ahead of `LC_ALL` and `LANG` and
/// leaves the character set alone; git has no `en` catalog, so its own
/// text is what prints.
pub(super) const ENGLISH_MESSAGES: (&str, &str) = ("LANGUAGE", "en");

/// Switch to an existing local branch (`git switch <name>`).
pub fn checkout_branch(root: &Path, name: &str) -> Result<String, String> {
    run_mutation_with_env(root, &["switch", name], &[ENGLISH_MESSAGES])
}

/// Check out a remote-tracking branch as local branch `name` tracking it
/// (`git switch -c feat --track upstream/feat`): the remote the user
/// picked, even when another remote has a branch of the same name (#1445).
/// The name is spelled out because `--track` alone guesses it by cutting
/// at the first `/`, which makes `my/fork/solo` a `fork/solo` branch.
pub fn track_remote_branch(root: &Path, remote_ref: &str, name: &str) -> Result<String, String> {
    run_mutation_with_env(
        root,
        &["switch", "-c", name, "--track", remote_ref],
        &[ENGLISH_MESSAGES],
    )
}

/// Create a new branch off the current HEAD and switch to it
/// (`git switch -c <name>`). Errors (e.g. name already exists) carry
/// git's verbatim message.
pub fn create_branch(root: &Path, name: &str) -> Result<String, String> {
    run_mutation(root, &["switch", "-c", name])
}

// --- Branch management ---------------------------------------------------

/// Create a new branch off an explicit base ref and switch to it
/// (`git switch -c <name> <base>`). Powers "Create Branch from…".
pub fn create_branch_from(root: &Path, name: &str, base: &str) -> Result<String, String> {
    run_mutation(root, &["switch", "-c", name, base])
}

/// Rename the current branch (`git branch -m <new>`).
pub fn rename_branch(root: &Path, new_name: &str) -> Result<String, String> {
    run_mutation(root, &["branch", "-m", new_name])
}

/// Delete a branch (`git branch -d <name>`). Uses the safe `-d`, which
/// refuses to drop unmerged work; the error is surfaced verbatim so the
/// user can decide whether to force.
pub fn delete_branch(root: &Path, name: &str) -> Result<String, String> {
    run_mutation_with_env(root, &["branch", "-d", "--", name], &[ENGLISH_MESSAGES])
}

/// Record the exact local tip a force-delete prompt is about. A fetch
/// or another client can move the branch while the prompt is open.
pub fn local_branch_tip(root: &Path, name: &str) -> Option<String> {
    if let Some(tip) = native::local_branch_tip(root, name) {
        return tip;
    }
    run_git(
        root,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{name}"),
        ],
    )
    .ok()
}

fn worktree_git_dir(wt: &Path) -> Option<std::path::PathBuf> {
    let dot_git = wt.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    if dot_git.is_file() {
        let content = std::fs::read_to_string(&dot_git).ok()?;
        let raw = content.lines().next()?.strip_prefix("gitdir:")?.trim();
        let target = Path::new(raw);
        return Some(if target.is_absolute() {
            target.to_path_buf()
        } else {
            wt.join(target)
        });
    }
    wt.join("HEAD").is_file().then(|| wt.to_path_buf())
}

fn worktree_operation_owns_branch(wt: &Path, full_ref: &str, name: &str) -> bool {
    let Some(git_dir) = worktree_git_dir(wt) else {
        return false;
    };
    let read_trimmed = |rel: &str| {
        std::fs::read_to_string(git_dir.join(rel))
            .ok()
            .map(|s| s.trim().to_string())
    };
    read_trimmed("rebase-merge/head-name").as_deref() == Some(full_ref)
        || read_trimmed("rebase-apply/head-name").as_deref() == Some(full_ref)
        || read_trimmed("BISECT_START")
            .as_deref()
            .is_some_and(|b| b == name || b == full_ref)
}

fn branch_owner_worktree(root: &Path, name: &str) -> Result<Option<String>, String> {
    let full_ref = format!("refs/heads/{name}");
    let worktrees =
        run_git(root, &["worktree", "list", "--porcelain", "-z"]).map_err(|e| e.to_string())?;
    let mut current_wt: Option<&str> = None;
    for entry in worktrees.split('\0') {
        if let Some(wt) = entry.strip_prefix("worktree ") {
            current_wt = Some(wt);
            if worktree_operation_owns_branch(Path::new(wt), &full_ref, name) {
                return Ok(Some(wt.to_string()));
            }
        } else if let Some(branch) = entry.strip_prefix("branch ") {
            if branch == full_ref {
                return Ok(Some(current_wt.unwrap_or("another worktree").to_string()));
            }
        } else if entry.is_empty() {
            current_wt = None;
        }
    }
    Ok(None)
}

/// Force-delete a local branch atomically conditional on its confirmed `tip`
/// (`git update-ref --no-deref -d refs/heads/<name> <tip>`) after verifying it
/// is not checked out or owned by an ongoing rebase/bisect in any worktree
/// (#988). Re-checks worktree ownership after the conditional deletion and
/// atomically restores the ref if another process acquired the branch in the
/// intervening window.
pub fn force_delete_branch(root: &Path, name: &str, tip: &str) -> Result<String, String> {
    force_delete_branch_with(root, name, tip, || {})
}

pub(super) fn force_delete_branch_with(
    root: &Path,
    name: &str,
    tip: &str,
    before_delete: impl FnOnce(),
) -> Result<String, String> {
    if tip.is_empty() || !tip.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("branch '{name}' changed while confirming deletion"));
    }
    if let Some(where_used) = branch_owner_worktree(root, name)? {
        return Err(format!(
            "cannot delete branch '{name}' used by worktree at '{where_used}'"
        ));
    }
    before_delete();
    let full_ref = format!("refs/heads/{name}");
    match run_mutation_with_env(
        root,
        &["update-ref", "--no-deref", "-d", &full_ref, tip],
        &[ENGLISH_MESSAGES],
    ) {
        Ok(_) => {
            // Re-check ownership after deletion: if another process checked out
            // or started rebasing/bisecting `name` right after the pre-check
            // while leaving its tip unchanged, restore the ref atomically only
            // while it is still absent (zero-OID old value) and refuse.
            match branch_owner_worktree(root, name) {
                Ok(None) => {}
                Ok(Some(where_used)) => {
                    let zero_oid = "0".repeat(tip.len());
                    let _ = run_mutation_with_env(
                        root,
                        &["update-ref", "--no-deref", &full_ref, tip, &zero_oid],
                        &[ENGLISH_MESSAGES],
                    );
                    return Err(format!(
                        "cannot delete branch '{name}' used by worktree at '{where_used}'"
                    ));
                }
                Err(err) => {
                    let zero_oid = "0".repeat(tip.len());
                    let _ = run_mutation_with_env(
                        root,
                        &["update-ref", "--no-deref", &full_ref, tip, &zero_oid],
                        &[ENGLISH_MESSAGES],
                    );
                    return Err(err);
                }
            }
            // Remove branch tracking config as `git branch -D` does; ignore
            // exit status when no `branch.<name>` section exists.
            let _ = run_mutation(
                root,
                &["config", "--remove-section", &format!("branch.{name}")],
            );
            let short_tip = &tip[..tip.len().min(7)];
            Ok(format!("Deleted branch {name} (was {short_tip})."))
        }
        Err(err)
            if err.contains("but expected")
                || err.contains("unable to resolve reference")
                || err.contains("is missing") =>
        {
            Err(format!("branch '{name}' changed while confirming deletion"))
        }
        Err(err) => Err(err),
    }
}

/// Whether a `git branch -d` error indicates the branch still has unmerged
/// commits (the prompt trigger for offering `git branch -D`, #988).
pub fn is_unmerged_branch_error(err: &str) -> bool {
    err.lines()
        .any(|line| line.starts_with("error: ") && line.contains("not fully merged"))
}

/// Merge `branch` into the current branch (`git merge <branch>`).
pub fn merge_branch(root: &Path, branch: &str) -> Result<String, String> {
    run_mutation_keeping_conflicts(root, &["merge", branch])
}

/// Rebase the current branch onto `branch` (`git rebase <branch>`).
pub fn rebase_branch(root: &Path, branch: &str) -> Result<String, String> {
    run_mutation_keeping_conflicts(root, &["rebase", branch])
}
