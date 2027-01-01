//! git.rs's own tests, moved out of git.rs (#2062).

use super::*;
use crate::test_git::test_git_command;
use tempfile::TempDir;

// --- Shared fixtures and helpers -----------------------------------------

/// Run `git -C p <args>`, returning stdout verbatim (exit status unchecked).
fn sh_git(p: &Path, args: &[&str]) -> String {
    let out = test_git_command()
        .arg("-C")
        .arg(p)
        .args(args)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// `git -C p <args>`, asserting it succeeded; its stdout, trimmed.
fn git_in(p: &Path, args: &[&str]) -> String {
    let out = test_git_command()
        .arg("-C")
        .arg(p)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Initialize an empty repository on `main` with a test author configured.
fn init_empty_repo(p: &Path) {
    git_in(p, &["init", "-q", "-b", "main"]);
    git_in(p, &["config", "user.email", "a@b"]);
    git_in(p, &["config", "user.name", "a"]);
}

/// Initialize a repository on `main` with a single committed `seed.txt`.
fn init_repo_with_commit(p: &Path) {
    init_empty_repo(p);
    std::fs::write(p.join("seed.txt"), "one\ntwo\n").unwrap();
    git_in(p, &["add", "."]);
    git_in(p, &["commit", "-q", "-m", "init"]);
}

/// Pin git's own `a/` and `b/` diff prefixes in `p`'s repository config,
/// which outranks the developer's: a test that looks for them in the
/// app's diff output then holds whatever `diff.noprefix` or
/// `diff.mnemonicPrefix` the developer set. The app reads either form
/// (#2020); only the test's expected text names one.
fn pin_diff_prefixes(p: &Path) {
    git_in(p, &["config", "diff.noprefix", "false"]);
    git_in(p, &["config", "diff.mnemonicPrefix", "false"]);
}

/// What `git <args>` prints in `p` when run as the app runs git, to
/// compare with the app's own output: both read the developer's git
/// config, so a setting there (diff prefixes, `core.abbrev`, a log
/// format) changes both alike. A `diff` or `show` also drops colour and
/// an external diff tool, as the app's `diff_text` always does (#1447),
/// so a `color.diff = always` or a `diff.external` there leaves the two
/// sides equal.
fn app_git_out(p: &Path, args: &[&str]) -> String {
    let mut git = crate::test_git::app_git(p);
    match args.split_first() {
        Some((sub, rest)) if matches!(*sub, "diff" | "show") => git
            .arg(sub)
            .args(["--no-color", "--no-ext-diff"])
            .args(rest),
        _ => git.args(args),
    };
    let out = git.output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Init a repo, commit a 20-line file, then edit line 2 and line 18
/// so the working tree carries two well-separated hunks.
fn repo_with_two_hunks(root: &Path) {
    init_empty_repo(root);
    let original: String = (1..=20).map(|i| format!("line{i}\n")).collect();
    std::fs::write(root.join("f.txt"), original).unwrap();
    git_in(root, &["add", "f.txt"]);
    git_in(root, &["commit", "-q", "-m", "init"]);
    let mut edited: Vec<String> = (1..=20).map(|i| format!("line{i}")).collect();
    edited[1] = "LINE2".into();
    edited[17] = "LINE18".into();
    std::fs::write(root.join("f.txt"), edited.join("\n") + "\n").unwrap();
}

/// #1236: `run.bat` stored LF in the index and CRLF in the working tree,
/// with `echo two` changed to `echo TWO`; `config` is extra setup.
fn crlf_checkout_with_one_edit(root: &Path, attrs: &str, config: &[(&str, &str)]) -> String {
    init_empty_repo(root);
    for (k, v) in config {
        git_in(root, &["config", k, v]);
    }
    std::fs::write(root.join(".gitattributes"), attrs).unwrap();
    let head = "echo one\r\necho two\r\necho three\r\necho four\r\n";
    std::fs::write(root.join("run.bat"), head).unwrap();
    git_in(root, &["add", "."]);
    git_in(root, &["commit", "-qm", "init"]);
    let work = head.replace("two", "TWO");
    std::fs::write(root.join("run.bat"), &work).unwrap();
    let head = read_file_at_head(root, "run.bat").unwrap();
    let head_lines: Vec<String> = head.lines().map(str::to_string).collect();
    let work_lines: Vec<String> = work.lines().map(str::to_string).collect();
    let diff = crate::diff::build_rows_with_line_endings(
        &head_lines,
        &work_lines,
        Some(&head),
        Some(&work),
    );
    let range = crate::diff::hunk_range_at(&diff.rows, 0).unwrap();
    crate::diff::hunk_patch(
        &diff.rows,
        &head_lines,
        &work_lines,
        &diff.left_crlf,
        diff.left_no_final_nl,
        &diff.right_crlf,
        diff.right_no_final_nl,
        "run.bat",
        range,
    )
}

/// Build the hunk-0 patch of `rel` between HEAD and the working tree.
fn head_vs_work_patch(root: &Path, rel: &str) -> String {
    let head = read_file_at_head(root, rel).unwrap();
    let work = std::fs::read_to_string(root.join(rel)).unwrap();
    let head_lines: Vec<String> = head.lines().map(str::to_string).collect();
    let work_lines: Vec<String> = work.lines().map(str::to_string).collect();
    let diff = crate::diff::build_rows_with_line_endings(&head_lines, &work_lines, None, None);
    let range = crate::diff::hunk_range_at(&diff.rows, 0).unwrap();
    crate::diff::hunk_patch(
        &diff.rows,
        &head_lines,
        &work_lines,
        &diff.left_crlf,
        diff.left_no_final_nl,
        &diff.right_crlf,
        diff.right_no_final_nl,
        rel,
        range,
    )
}

/// True when `rel` shows up as a staged entry in `git status --porcelain`
/// (index column non-space, non-`?`).
fn is_staged(p: &Path, rel: &str) -> bool {
    query_changes(p)
        .iter()
        .any(|e| e.path == rel && e.kind.section() == ChangeSection::Staged)
}

/// What plain `--porcelain` (no `--ignored`) reports, as the positive
/// control for the ignored-file case: it must see NOTHING there, or the
/// assertion that `lane_removal_block` catches it proves nothing.
fn plain_status_is_clean(lane: &Path) -> bool {
    sh_git(lane, &["status", "--porcelain"]).trim().is_empty()
}

/// #1447 fixture: a repo with `seed.txt` committed and an edit staged.
fn repo_with_a_staged_edit() -> (TempDir, String) {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    let head = git_in(p, &["rev-parse", "HEAD"]);
    std::fs::write(p.join("seed.txt"), "one\nTWO\n").unwrap();
    git_in(p, &["add", "seed.txt"]);
    (tmp, head)
}

/// #1444 fixture: `feature` branched from `main` and added
/// `feature.py`; `main` then got a teammate's `teammate.py` and an
/// `app.py` change. HEAD is `feature`.
fn branch_behind_a_moved_main() -> TempDir {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_empty_repo(p);
    std::fs::write(p.join("app.py"), "def a():\n    return 1\n").unwrap();
    git_in(p, &["add", "."]);
    git_in(p, &["commit", "-qm", "init"]);
    git_in(p, &["checkout", "-qb", "feature"]);
    std::fs::write(p.join("feature.py"), "def feature():\n    return 2\n").unwrap();
    git_in(p, &["add", "."]);
    git_in(p, &["commit", "-qm", "add feature"]);
    git_in(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("teammate.py"), "def teammate():\n    return 3\n").unwrap();
    std::fs::write(p.join("app.py"), "def a():\n    return 10\n").unwrap();
    git_in(p, &["add", "."]);
    git_in(p, &["commit", "-qm", "teammate work"]);
    git_in(p, &["checkout", "-q", "feature"]);
    tmp
}

/// A committed repo with `seed.txt` and `wip.txt` both edited.
fn repo_with_two_edits(p: &Path) {
    init_repo_with_commit(p);
    std::fs::write(p.join("wip.txt"), "draft\n").unwrap();
    git_in(p, &["add", "wip.txt"]);
    git_in(p, &["commit", "-qm", "add wip"]);
    std::fs::write(p.join("seed.txt"), "one\ntwo\nready\n").unwrap();
    std::fs::write(p.join("wip.txt"), "draft\nnot ready\n").unwrap();
}

/// #989: the issue's repro, a merge stopped on a conflict in README.md.
fn repo_in_a_conflicted_merge() -> TempDir {
    let tmp = TempDir::new().unwrap();
    let script = r#"set -e
git init -q -b main && git config user.email a@b && git config user.name a
printf '# Orders\n\nRun `python pricing.py`.\n' > README.md && git add . && git commit -qm init
git checkout -qb hotfix && sed 's/python pricing.py/python -m pricing/' README.md > README.tmp && mv README.tmp README.md && git commit -qam fix
git checkout -q main && sed 's/python pricing.py/uv run pricing.py/' README.md > README.tmp && mv README.tmp README.md && git commit -qam uv
! git merge -q hotfix >/dev/null 2>&1"#;
    let out = Command::new("sh")
        .args(["-c", script])
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    tmp
}

/// A repo whose `*.txt` files go through a rot13 clean/smudge filter: the
/// index and HEAD hold rot13 text, the working tree plain text, the way
/// Git LFS keeps a pointer in git and the real file on disk (#1238).
fn filtered_repo(root: &Path) {
    filtered_repo_with(root, "rot13");
}

/// [`filtered_repo`] with the driver configured under `name`.
fn filtered_repo_with(root: &Path, name: &str) {
    init_empty_repo(root);
    let rot13 = "tr A-Za-z N-ZA-Mn-za-m";
    git_in(root, &["config", &format!("filter.{name}.clean"), rot13]);
    git_in(root, &["config", &format!("filter.{name}.smudge"), rot13]);
    std::fs::write(
        root.join(".gitattributes"),
        format!("*.txt filter={name}\n"),
    )
    .unwrap();
    let body: String = (1..=12).map(|i| format!("row {i}\n")).collect();
    std::fs::write(root.join("data.txt"), &body).unwrap();
    std::fs::write(root.join("notes.md"), &body).unwrap();
    git_in(root, &["add", "."]);
    git_in(root, &["commit", "-q", "-m", "init"]);
    for name in ["data.txt", "notes.md"] {
        let text = std::fs::read_to_string(root.join(name)).unwrap();
        std::fs::write(root.join(name), text.replace("row 5\n", "row FIVE\n")).unwrap();
    }
}

/// [`filtered_repo`] with its edits committed: HEAD~1 holds `row 5`,
/// HEAD holds `row FIVE`, in both the filtered and the plain file.
fn filtered_history(root: &Path) {
    filtered_repo(root);
    git_in(root, &["commit", "-q", "-am", "Rename row 5"]);
}

/// The `-`/`+` lines of a unified diff, headers left out.
fn changed_lines(diff: &str) -> Vec<&str> {
    diff.lines()
        .filter(|l| l.starts_with(['-', '+']) && !l.starts_with("---") && !l.starts_with("+++"))
        .collect()
}

/// A repository with `src/main.rs` committed on `main` and `origin` at
/// `url`; `pushed` fakes the push with a remote-tracking ref.
fn share_repo(url: &str, pushed: bool) -> (TempDir, PathBuf, String) {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    std::fs::create_dir(p.join("src")).unwrap();
    std::fs::write(
        p.join("src/main.rs"),
        "fn main() {\n    println!(\"hi\");\n}\n",
    )
    .unwrap();
    git_in(p, &["add", "."]);
    git_in(p, &["commit", "-q", "-m", "main"]);
    git_in(p, &["remote", "add", "origin", url]);
    if pushed {
        git_in(p, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    }
    let sha = run_git(p, &["rev-parse", "HEAD"]).unwrap();
    let file = p.join("src/main.rs");
    (tmp, file, sha)
}

/// #2577: a repository whose `main` has two commits, so a ref can be moved
/// back and forth between them.
fn repo_with_two_commits() -> TempDir {
    let tmp = TempDir::new().unwrap();
    init_repo_with_commit(tmp.path());
    git_in(
        tmp.path(),
        &["commit", "-q", "--allow-empty", "-m", "second"],
    );
    tmp
}

/// #2577: a watch on `p` with its stamps taken, and still quiet.
fn settled_watch(p: &Path) -> GitStateWatch {
    let mut watch = GitStateWatch::default();
    assert!(!watch.moved(&query(p)), "the first look only takes stamps");
    assert!(!watch.moved(&query(p)), "nothing moved yet");
    watch
}

// --- Message & pure parser tests -----------------------------------------

/// Git 2.43's text for a `git merge feature` that stopped on a conflict
/// (all of it on stdout).
const MERGE_CONFLICT_858: &str = "Auto-merging pricing.py\nCONFLICT (content): Merge conflict in pricing.py\nAutomatic merge failed; fix conflicts and then commit the result.";
/// `git rebase feature` stopped on a conflict: stdout (the conflict),
/// then stderr, whose first line git redrew over its `Rebasing (1/1)`
/// progress with a carriage return.
const REBASE_CONFLICT_858: &str = "Auto-merging pricing.py\nCONFLICT (content): Merge conflict in pricing.py\nRebasing (1/1)\rerror: could not apply ffb4d23... main: raise free shipping\nhint: Resolve all conflicts manually, mark them as resolved with\nhint: \"git add/rm <conflicted_files>\", then run \"git rebase --continue\".\nhint: You can instead skip this commit: run \"git rebase --skip\".\nhint: To abort and get back to the state before \"git rebase\", run \"git rebase --abort\".\nCould not apply ffb4d23... main: raise free shipping";

/// #858: `summary_line`, `headline`, and `result_line` extract git's ref
/// update or result line past noise, `Auto-merging`, carriage-return
/// redraws, diffstats, and status dumps.
#[test]
fn summary_headline_and_result_line_extract_git_messages() {
    for (label, input, expected) in [
        (
            "new branch ref update",
            "To /tmp/r.git\n * [new branch]      main -> main",
            "[new branch] main -> main",
        ),
        (
            "plain single line",
            "Everything up-to-date",
            "Everything up-to-date",
        ),
        (
            "first line past preamble",
            "On branch main\nYour branch is up to date.\n\nnothing to commit",
            "nothing to commit",
        ),
        ("only noise is empty", "remote: a\nremote: b\nhint: c", ""),
    ] {
        assert_eq!(summary_line(input), expected, "summary_line: {label}");
    }

    for (label, input, expected) in [
        (
            "skips Auto-merging",
            "Auto-merging pricing.py\nMerge made by the 'ort' strategy.\n pricing.py | 2 +-\n 1 file changed, 1 insertion(+), 1 deletion(-)",
            "Merge made by the 'ort' strategy.",
        ),
        (
            "reads redrawn line after CR + erase",
            "Rebasing (1/1)\r\u{1b}[KSuccessfully rebased and updated refs/heads/rb.",
            "Successfully rebased and updated refs/heads/rb.",
        ),
        (
            "keeps commit subject headline",
            "[main 5a6cd5c] fix: one line\n 1 file changed, 1 insertion(+)",
            "[main 5a6cd5c] fix: one line",
        ),
    ] {
        assert_eq!(headline(input), expected, "headline: {label}");
    }
    assert!(
        !headline("Auto-merging pricing.py").is_empty(),
        "only Auto-merging still reports a non-empty headline"
    );

    for (label, input, expected) in [
        (
            "fast-forward",
            "Updating 5d25c91..f79a881\nFast-forward\n f.txt | 1 +\n 1 file changed, 1 insertion(+)",
            "Fast-forward",
        ),
        (
            "rebased after fetch",
            "From /tmp/r\n   5d25c91..f79a881  main       -> origin/main\nRebasing (1/2)\rRebasing (2/2)\r\r\u{1b}[KSuccessfully rebased and updated refs/heads/main.",
            "Successfully rebased and updated refs/heads/main.",
        ),
        (
            "ort merge",
            "Auto-merging f.txt\nMerge made by the 'ort' strategy.\n f.txt | 1 +",
            "Merge made by the 'ort' strategy.",
        ),
        (
            "stash pop past status dump",
            "On branch main\nChanges not staged for commit:\n  (use \"git add <file>...\" to update what will be committed)\n\tmodified:   g.txt\n\nno changes added to commit (use \"git add\" and/or \"git commit -a\")\nDropped refs/stash@{0} (4f2e1d0)",
            "Dropped refs/stash@{0} (4f2e1d0)",
        ),
        (
            "commit subject kept verbatim",
            "[main 5a6cd5c] fix: a -> b  twice\n 1 file changed",
            "[main 5a6cd5c] fix: a -> b  twice",
        ),
        (
            "fetched ref update",
            "From /tmp/r\n   a3fecf9..117b94a  main       -> origin/main",
            "a3fecf9..117b94a main -> origin/main",
        ),
        (
            "push negotiation warning then forced update",
            "fatal: expected 'acknowledgments', received 'packfile'\nwarning: push negotiation failed; proceeding anyway with push\nTo /tmp/r.git\n + 915bd5e...74d526d main -> main (forced update)",
            "915bd5e...74d526d main -> main (forced update)",
        ),
        (
            "lone Already up to date",
            "Already up to date.",
            "Already up to date.",
        ),
        (
            "lone Everything up-to-date",
            "Everything up-to-date",
            "Everything up-to-date",
        ),
        (
            "tracking branch message",
            "branch 'newb' set up to track 'origin/newb'.",
            "branch 'newb' set up to track 'origin/newb'.",
        ),
        (
            "pure noise is empty",
            "M\tseed.txt\nYour branch is up to date with 'origin/main'.",
            "",
        ),
        ("empty string", "", ""),
    ] {
        assert_eq!(result_line(input), expected, "result_line: {label}");
    }
}

/// #858 & #925: `error_line` prioritizes conflicts, rejected push refs,
/// `error:`/`fatal:` lines (with redrawn CR text and listed checkout files),
/// and never returns empty for noise-only text; `local_changes_block_switch`
/// distinguishes tracked edits from untracked-file refusals.
#[test]
fn error_line_and_switch_block_classify_git_failures() {
    let merge_three = "Auto-merging a.py\nCONFLICT (content): Merge conflict in a.py\nAuto-merging b.py\nCONFLICT (content): Merge conflict in b.py\nAuto-merging pricing.py\nCONFLICT (content): Merge conflict in pricing.py\nAutomatic merge failed; fix conflicts and then commit the result.";
    let pull_conflict = "Auto-merging pricing.py\nCONFLICT (content): Merge conflict in pricing.py\nAutomatic merge failed; fix conflicts and then commit the result.\nFrom github.com:o/r\n   5a6cd5c..9f1e2d3  main       -> origin/main";
    let stash_pop_conflict = "Auto-merging pricing.py\nCONFLICT (content): Merge conflict in pricing.py\nOn branch main\nUnmerged paths:\n  (use \"git restore --staged <file>...\" to unstage)\n  (use \"git add <file>...\" to mark resolution)\n\tboth modified:   pricing.py\n\nno changes added to commit (use \"git add\" and/or \"git commit -a\")\nThe stash entry is kept in case you need it again.";
    let switch_refused = "error: Your local changes to the following files would be overwritten by checkout:\n\ta.txt\nPlease commit your changes or stash them before you switch branches.\nAborting";
    let switch_many = switch_refused.replace("\ta.txt", "\ta.txt\n\tb.txt\n\tc.txt\n\td.txt");
    let switch_untracked = "error: The following untracked working tree files would be overwritten by checkout:\n\tb.txt\nPlease move or remove them before you switch branches.\nAborting";
    let switch_both = switch_refused.replace("\nAborting", "\n") + switch_untracked;

    for (label, input, expected) in [
        ("hint fallback", "hint: only a hint", "hint: only a hint"),
        (
            "merge conflict",
            MERGE_CONFLICT_858,
            "1 conflict (pricing.py)",
        ),
        (
            "3 merge conflicts",
            merge_three,
            "3 conflicts (a.py, b.py, pricing.py)",
        ),
        (
            "rebase conflict",
            REBASE_CONFLICT_858,
            "1 conflict (pricing.py)",
        ),
        (
            "pull conflict beats fetch ref",
            pull_conflict,
            "1 conflict (pricing.py)",
        ),
        (
            "stash pop conflict",
            stash_pop_conflict,
            "1 conflict (pricing.py)",
        ),
        (
            "rebase stderr CR redraw + error:",
            "Rebasing (1/1)\rerror: could not apply ffb4d23... main: raise free shipping\nhint: Resolve all conflicts manually, mark them as resolved with\nCould not apply ffb4d23... main: raise free shipping",
            "error: could not apply ffb4d23... main: raise free shipping",
        ),
        (
            "pull non-ff fatal beats fetch ref",
            "From github.com:o/r\n * branch            main       -> FETCH_HEAD\nhint: Diverging branches can't be fast-forwarded.\nfatal: Not possible to fast-forward, aborting.",
            "fatal: Not possible to fast-forward, aborting.",
        ),
        (
            "only Auto-merging",
            "Auto-merging pricing.py",
            "Auto-merging pricing.py",
        ),
        (
            "rejected push ref beats error:",
            "To github.com:o/r.git\n ! [rejected]        main -> main (fetch first)\nerror: failed to push some refs to 'github.com:o/r.git'\nhint: Updates were rejected because the remote contains work that you do",
            "[rejected] main -> main (fetch first)",
        ),
        (
            "first fatal line",
            "fatal: 'origin' does not appear to be a git repository\nfatal: Could not read from remote repository.\n\nPlease make sure you have the correct access rights",
            "fatal: 'origin' does not appear to be a git repository",
        ),
        (
            "nothing to commit past preamble",
            "On branch main\nYour branch is up to date with 'origin/main'.\n\nnothing to commit, working tree clean",
            "nothing to commit, working tree clean",
        ),
        (
            "switch refusal names 1 file",
            switch_refused,
            "error: Your local changes to the following files would be overwritten by checkout: a.txt",
        ),
        (
            "switch refusal truncates past 3 files",
            &switch_many,
            "error: Your local changes to the following files would be overwritten by checkout: a.txt, b.txt, c.txt, \u{2026}",
        ),
        (
            "switch untracked refusal names file",
            switch_untracked,
            "error: The following untracked working tree files would be overwritten by checkout: b.txt",
        ),
    ] {
        assert_eq!(error_line(input), expected, "error_line: {label}");
    }
    assert!(
        !error_line("Auto-merging a.py\nAuto-merging b.py").is_empty(),
        "multiple Auto-merging lines still produce non-empty error_line"
    );

    assert!(local_changes_block_switch(switch_refused));
    assert!(!local_changes_block_switch(switch_untracked));
    assert!(
        !local_changes_block_switch(&switch_both),
        "when both tracked and untracked files block switch, a stash will not clear it"
    );
}

/// #858: `conflict_summary` deduplicates and caps named conflicts at three,
/// keeping lone non-content conflicts verbatim; `failure_line` pairs the
/// operation name with conflicts or the error line.
#[test]
fn conflict_summary_and_failure_line_format_conflicts_and_errors() {
    let five = (1..=5)
        .map(|i| format!("Auto-merging f{i}.py\nCONFLICT (content): Merge conflict in f{i}.py"))
        .collect::<Vec<_>>()
        .join("\n");
    let modify_delete = "CONFLICT (modify/delete): report.py deleted in feature and modified in HEAD.  Version HEAD of report.py left in tree.\nAutomatic merge failed; fix conflicts and then commit the result.";
    let mixed = format!("{modify_delete}\n{MERGE_CONFLICT_858}");

    for (label, input, expected) in [
        (
            "single content conflict",
            MERGE_CONFLICT_858,
            Some("1 conflict (pricing.py)"),
        ),
        (
            "five conflicts truncated to 3",
            five.as_str(),
            Some("5 conflicts (f1.py, f2.py, f3.py, \u{2026})"),
        ),
        (
            "duplicate file counted once",
            "CONFLICT (add/add): Merge conflict in a.py\nCONFLICT (content): Merge conflict in a.py",
            Some("1 conflict (a.py)"),
        ),
        (
            "lone modify/delete keeps git line",
            modify_delete,
            Some(
                "CONFLICT (modify/delete): report.py deleted in feature and modified in HEAD. Version HEAD of report.py left in tree.",
            ),
        ),
        (
            "mixed modify/delete and content",
            mixed.as_str(),
            Some("2 conflicts (pricing.py, \u{2026})"),
        ),
        ("Auto-merging only", "Auto-merging pricing.py", None),
        (
            "non-conflict error",
            "error: cannot rebase: You have unstaged changes.",
            None,
        ),
    ] {
        assert_eq!(conflict_summary(input).as_deref(), expected, "{label}");
    }

    for (op, input, expected) in [
        (
            "Merge",
            MERGE_CONFLICT_858,
            "Merge: 1 conflict (pricing.py)",
        ),
        (
            "Rebase",
            REBASE_CONFLICT_858,
            "Rebase: 1 conflict (pricing.py)",
        ),
        (
            "Rebase",
            "error: cannot rebase: You have unstaged changes.\nerror: Please commit or stash them.",
            "Rebase failed: error: cannot rebase: You have unstaged changes.",
        ),
        (
            "Merge",
            "merge: nosuch - not something we can merge",
            "Merge failed: merge: nosuch - not something we can merge",
        ),
        (
            "Merge",
            "Auto-merging pricing.py",
            "Merge failed: Auto-merging pricing.py",
        ),
    ] {
        assert_eq!(failure_line(op, input), expected, "failure_line({op})");
    }
}

/// Pure status-header parsers: `parse_branch`, `parse_ahead_behind`, and
/// `porcelain_z_rows` (#2629 badge counts matching Source Control rows).
#[test]
fn parse_branch_ahead_behind_and_porcelain_z_rows() {
    for (input, expected) in [
        ("main\n", Some("main")),
        ("feature/cool-thing\n", Some("feature/cool-thing")),
        ("", None),
        ("   \n", None),
    ] {
        assert_eq!(parse_branch(input.into()).as_deref(), expected, "{input:?}");
    }

    for (input, expected) in [
        ("3\t2", (3, 2)),
        ("0\t0", (0, 0)),
        ("12\t0\n", (12, 0)),
        ("", (0, 0)),
        ("?", (0, 0)),
    ] {
        assert_eq!(parse_ahead_behind(input), expected, "{input:?}");
    }

    for (label, raw, expected) in [
        ("empty", b"".as_slice(), 0),
        ("single NUL", b"\0".as_slice(), 0),
        ("one unstaged edit", b" M src/app.rs\0".as_slice(), 1),
        (
            "partly staged counts as two rows",
            b"MM Cargo.toml\0 M src/lib.rs\0".as_slice(),
            3,
        ),
        (
            "rename skips source record",
            b"R  new.rs\0old.rs\0?? x.txt\0UU both.rs\0".as_slice(),
            3,
        ),
    ] {
        assert_eq!(porcelain_z_rows(raw), expected, "{label}");
    }
    let listed = parse_porcelain_changes(" M a\nMM b\nR  c -> d\n?? e\nUU f\n").len();
    assert_eq!(
        porcelain_z_rows(b" M a\0MM b\0R  d\0c\0?? e\0UU f\0"),
        listed,
        "badge count matches the rows the panel lists"
    );
}

/// `parse_porcelain_changes` decodes each status kind, splits partially
/// staged files, unquotes paths, and `ChangeKind::section` groups rows.
#[test]
fn parse_porcelain_changes_and_sections() {
    struct Case<'a> {
        label: &'a str,
        input: &'a str,
        expected: &'a [(&'a str, ChangeKind)],
    }

    let cases = [
        Case {
            label: "unstaged modified",
            input: " M src/app.rs\n",
            expected: &[("src/app.rs", ChangeKind::Modified)],
        },
        Case {
            label: "staged modified",
            input: "M  src/app.rs\n",
            expected: &[("src/app.rs", ChangeKind::StagedModified)],
        },
        Case {
            label: "partially staged emits two rows",
            input: "MM src/app.rs\n",
            expected: &[
                ("src/app.rs", ChangeKind::StagedModified),
                ("src/app.rs", ChangeKind::Modified),
            ],
        },
        Case {
            label: "untracked",
            input: "?? scratch.txt\n",
            expected: &[("scratch.txt", ChangeKind::Untracked)],
        },
        Case {
            label: "rename takes destination path",
            input: "R  old.txt -> new.txt\n",
            expected: &[("new.txt", ChangeKind::StagedRenamed)],
        },
        Case {
            label: "de-quotes paths with spaces",
            input: "?? \"linked_list copy.py\"\n",
            expected: &[("linked_list copy.py", ChangeKind::Untracked)],
        },
        Case {
            label: "conflict",
            input: "UU merge.txt\n",
            expected: &[("merge.txt", ChangeKind::Conflicted)],
        },
    ];

    for case in cases {
        let expected: Vec<ChangeEntry> = case
            .expected
            .iter()
            .map(|&(path, kind)| ChangeEntry {
                path: path.to_string(),
                kind,
                ..Default::default()
            })
            .collect();
        assert_eq!(
            parse_porcelain_changes(case.input),
            expected,
            "{}",
            case.label
        );
    }

    for (kind, section) in [
        (ChangeKind::StagedAdded, ChangeSection::Staged),
        (ChangeKind::Modified, ChangeSection::Changes),
        (ChangeKind::Untracked, ChangeSection::Untracked),
        (ChangeKind::Conflicted, ChangeSection::Conflicts),
    ] {
        assert_eq!(kind.section(), section, "{kind:?}");
    }
}

/// `unquote_porcelain_path` passes plain ASCII through and decodes quoted
/// spaces, C-style escapes, and octal UTF-8 sequences.
#[test]
fn unquote_porcelain_path_handles_plain_quoted_escapes_and_octal() {
    for (raw, expected) in [
        ("README.md", "README.md"),
        ("src/main.rs", "src/main.rs"),
        ("\"linked_list copy.py\"", "linked_list copy.py"),
        (r#""line\nbreak.txt""#, "line\nbreak.txt"),
        (r#""quote\"inside.txt""#, "quote\"inside.txt"),
        (r#""back\\slash.txt""#, "back\\slash.txt"),
        (r#""f\303\244.txt""#, "fä.txt"),
    ] {
        assert_eq!(unquote_porcelain_path(raw), expected, "{raw}");
    }
}

/// `parse_numstat` extracts line counts for plain, binary, quoted, and
/// `-z` renamed paths (#1164).
#[test]
fn parse_numstat_handles_plain_binary_quoted_and_renamed_paths() {
    let map = parse_numstat("12\t3\tsrc/app.rs\x005\t0\tREADME.md\x00-\t-\tassets/logo.png\x00");
    assert_eq!(map.get("src/app.rs"), Some(&(12, 3)));
    assert_eq!(map.get("README.md"), Some(&(5, 0)));
    assert_eq!(map.get("assets/logo.png"), Some(&(0, 0)));

    let quoted = parse_numstat("1\t0\tmy \"notes\".md\x00");
    assert_eq!(quoted.get("my \"notes\".md"), Some(&(1, 0)));

    let renamed = parse_numstat(
        "1\t1\t\x00dir1/a.txt\x00dir2/a.txt\x00\
         1\t1\tplain.txt\x00\
         2\t1\t\x00src/old.rs\x00src/new.rs\x00",
    );
    assert_eq!(renamed.get("dir2/a.txt"), Some(&(1, 1)));
    assert_eq!(renamed.get("plain.txt"), Some(&(1, 1)));
    assert_eq!(renamed.get("src/new.rs"), Some(&(2, 1)));
    assert_eq!(renamed.len(), 3, "{renamed:?}");
}

/// #1513: each porcelain status maps to its Explorer letter, a partially
/// staged file keeps its strongest status, folders roll up the strongest
/// status beneath them, the root is never decorated, and a workspace root
/// inside the repository keeps only its own changes.
#[test]
fn decorations_roll_up_and_stay_inside_workspace_root() {
    use GitDecoration as D;
    let root = Path::new("/w");
    let porcelain = b" M a.py\0?? c.py\0A  d.py\0R  new.py\0old.py\0UU x.py\0 D gone.py\0AM part.py\0?? pkg/new.py\0 M pkg/old.py\0?? pkg/deep/n.py\0 M lib/x/y.py\0?? lib/z.py\0";
    let got = parse_decorations(root, "", porcelain);
    let at = |p: &str| got.get(&root.join(p)).copied();
    assert_eq!(at("a.py"), Some(D::Modified));
    assert_eq!(at("c.py"), Some(D::Untracked));
    assert_eq!(at("d.py"), Some(D::Added));
    assert_eq!(at("new.py"), Some(D::Renamed));
    assert_eq!(at("old.py"), None, "a rename decorates its destination");
    assert_eq!(at("x.py"), Some(D::Conflicted));
    assert_eq!(at("gone.py"), Some(D::Deleted));
    assert_eq!(
        at("part.py"),
        Some(D::Modified),
        "AM: the strongest of the two"
    );
    assert_eq!(
        at("pkg"),
        Some(D::Modified),
        "untracked first, modified wins"
    );
    assert_eq!(at("pkg/deep"), Some(D::Untracked));
    assert_eq!(
        at("lib"),
        Some(D::Modified),
        "modified first, untracked does not demote"
    );
    assert_eq!(at("lib/x"), Some(D::Modified));
    assert_eq!(got.get(root), None, "the root row is never decorated");
    let letters: String = [
        D::Untracked,
        D::Added,
        D::Renamed,
        D::Deleted,
        D::Modified,
        D::Conflicted,
    ]
    .map(GitDecoration::letter)
    .iter()
    .collect();
    assert_eq!(letters, "UARDM!");

    let sub_root = Path::new("/repo/app");
    let scoped = parse_decorations(
        sub_root,
        "app/\n",
        b" M app/src/x.py\0 M other/y.py\0?? apple.py\0",
    );
    assert_eq!(
        scoped.keys().cloned().collect::<HashSet<_>>(),
        HashSet::from([sub_root.join("src/x.py"), sub_root.join("src")])
    );
    assert!(parse_decorations(root, "", b"").is_empty());
}

/// #1513: a decoration keys the exact path bytes, so a filename that is
/// not UTF-8 and a rename whose source contains ` -> ` still mark the
/// file the tree holds.
#[cfg(unix)]
#[test]
fn decorations_keep_exact_path_bytes() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let root = Path::new("/w");
    let got = parse_decorations(
        root,
        "",
        b" M bad\xff.py\0R  new.py\0a -> b.py\0?? sp ace.py\0",
    );
    assert_eq!(
        got.get(&root.join(OsStr::from_bytes(b"bad\xff.py"))),
        Some(&GitDecoration::Modified)
    );
    assert_eq!(got.get(&root.join("new.py")), Some(&GitDecoration::Renamed));
    assert_eq!(
        got.get(&root.join("sp ace.py")),
        Some(&GitDecoration::Untracked)
    );
    assert_eq!(got.len(), 3, "the rename source is not decorated: {got:?}");
}

/// Pure history parsers: `parse_commit_graph`, `parse_file_history`, and
/// `humanize_age` (including clamping negative deltas to zero).
#[test]
fn parse_commit_graph_file_history_and_humanize_age() {
    let line = format!(
        "{h}\x1f{s}\x1f{p1} {p2}\x1fHEAD -> main, tag: v1.0, origin/main\x1ffeat: merge\x1fvitali87\x1f1000",
        h = "a".repeat(40),
        s = "aaaaaaa",
        p1 = "b".repeat(40),
        p2 = "c".repeat(40),
    );
    let commits = parse_commit_graph(&line, 4600);
    assert_eq!(commits.len(), 1);
    let c = &commits[0];
    assert_eq!(c.short_hash, "aaaaaaa");
    assert_eq!(c.parents, ["b".repeat(40), "c".repeat(40)]);
    assert_eq!(c.refs, ["HEAD -> main", "tag: v1.0", "origin/main"]);
    assert_eq!(c.summary, "feat: merge");
    assert_eq!(c.age_secs, 3600);

    let root_line = format!(
        "{h}\x1fddddddd\x1f\x1f\x1finit\x1ft\x1f1",
        h = "d".repeat(40)
    );
    let root_commits = parse_commit_graph(&root_line, 1);
    assert!(root_commits[0].parents.is_empty());
    assert!(root_commits[0].refs.is_empty());

    let hist_out = "abc123\x1ffix: thing\x1fvitali87\x1f9996\n\
                    def456\x1ffeat: thing\x1falice\x1f7600";
    let entries = parse_file_history(hist_out, 10_000);
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].short_hash, "abc123");
    assert_eq!(entries[0].summary, "fix: thing");
    assert_eq!(entries[0].author, "vitali87");
    assert_eq!(entries[0].age_secs, 4);
    assert_eq!(entries[1].age_secs, 2400);
    assert!(parse_file_history("oops-no-fields", 10_000).is_empty());

    for (secs, expected) in [
        (-100, "0 seconds ago"),
        (0, "0 seconds ago"),
        (45, "45 seconds ago"),
        (60, "1 minute ago"),
        (120, "2 minutes ago"),
        (3600, "1 hour ago"),
        (7200, "2 hours ago"),
        (86_400, "1 day ago"),
        (2 * 86_400, "2 days ago"),
    ] {
        assert_eq!(humanize_age(secs), expected, "{secs}s");
    }
}

/// `parse_blame` emits one entry per line, flags the all-zero uncommitted
/// hash, and reuses the first commit description across later lines (#1707).
#[test]
fn parse_blame_groups_lines_and_reuses_commit_records() {
    let out = "\
abcdef0123456789abcdef0123456789abcdef01 1 1 1
author Vitali
author-time 9996
summary fix: the thing
filename seed.txt
\tone
0000000000000000000000000000000000000000 2 2 1
author Not Committed Yet
author-time 9999
summary Version of seed.txt from seed.txt
filename seed.txt
\ttwo
1111111111111111111111111111111111111111 3 3 1
author Alice
author-time 9000
summary add three
filename seed.txt
\tthree
abcdef0123456789abcdef0123456789abcdef01 4 4 1
filename seed.txt
\tfour
";
    let b = parse_blame(out, 10_000);
    assert_eq!(b.len(), 4, "one entry per source line");

    let (first, text) = b.line(0).unwrap();
    assert_eq!(first.hash, "abcdef0123456789abcdef0123456789abcdef01");
    assert_eq!(first.short_hash(), "abcdef01");
    assert_eq!(first.author, "Vitali");
    assert_eq!(first.summary, "fix: the thing");
    assert_eq!(first.age_secs, 4, "now (10000) minus author-time (9996)");
    assert!(!first.uncommitted);
    assert_eq!(text, Some("one"));

    assert!(
        b.line(1).unwrap().0.uncommitted,
        "the zero hash marks an uncommitted line"
    );
    assert_eq!(b.line(2).unwrap().0.author, "Alice");

    let (fourth, text) = b.line(3).unwrap();
    assert_eq!(text, Some("four"));
    assert_eq!(fourth.author, "Vitali");
    assert_eq!(fourth.summary, "fix: the thing");
    assert_eq!(fourth.age_secs, 4);
    assert_eq!(fourth.short_hash(), "abcdef01");
    assert!(
        std::ptr::eq(first, fourth),
        "two lines of one commit share its record"
    );
}

/// A lane's branch name and directory come from one slug, and both are
/// safe to hand to git and to the filesystem (#348).
#[test]
fn a_lane_name_becomes_a_safe_branch_and_directory() {
    let plan = |name: &str| WorktreeLane::plan(Path::new("/repos/croft"), name);

    let p = plan("fix the parser").expect("an ordinary name");
    assert_eq!(p.branch, "agent/fix-the-parser");
    assert_eq!(p.path, PathBuf::from("/repos/croft-fix-the-parser"));
    assert!(
        !p.path.starts_with("/repos/croft/"),
        "a lane must not nest inside its own repo: {}",
        p.path.display()
    );

    for name in [
        "a..b", "a b", "a~b", "a^b", "a:b", "a?b", "a*b", "a[b", "a\\b",
    ] {
        let p = plan(name).unwrap_or_else(|| panic!("{name} should still plan"));
        assert!(
            !p.branch.contains("..")
                && !p.branch.contains(' ')
                && !p.branch.contains(['~', '^', ':', '?', '*', '[', '\\']),
            "{name} produced an unsafe branch: {}",
            p.branch
        );
    }

    let long = plan(&"parser".repeat(50)).expect("a long name still plans");
    let dir = long
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    assert!(dir.len() < 100, "directory name is {} bytes", dir.len());
    assert!(!long.branch.ends_with('-'), "branch: {}", long.branch);

    for empty in ["", "   ", "///", "..."] {
        assert!(plan(empty).is_none(), "{empty:?} must not yield a lane");
    }
}

// --- Hunk patching, CRLF & clean/smudge filters --------------------------

/// `apply_patch` stages, unstages, and reverts only the targeted hunk while
/// leaving other hunks untouched.
#[test]
fn apply_patch_stages_unstages_and_reverts_a_single_hunk() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    repo_with_two_hunks(root);
    let patch = head_vs_work_patch(root, "f.txt");

    apply_patch(root, &patch, true, false).unwrap();
    let staged = sh_git(root, &["diff", "--cached"]);
    assert!(staged.contains("+LINE2"), "hunk 1 must be staged: {staged}");
    assert!(
        !staged.contains("LINE18"),
        "hunk 2 must NOT be staged: {staged}"
    );
    let unstaged = sh_git(root, &["diff"]);
    assert!(
        unstaged.contains("+LINE18"),
        "hunk 2 must stay in the working tree: {unstaged}"
    );

    // Round-trip: unstage the same hunk again.
    apply_patch(root, &patch, true, true).unwrap();
    let staged = sh_git(root, &["diff", "--cached"]);
    assert!(
        staged.trim().is_empty(),
        "reverse cached apply must empty the index diff: {staged}"
    );

    // Revert only hunk 1 in the working tree; hunk 2 survives.
    apply_patch(root, &patch, false, true).unwrap();
    let after = std::fs::read_to_string(root.join("f.txt")).unwrap();
    assert!(after.contains("line2\n"), "hunk 1 must be reverted");
    assert!(!after.contains("LINE2"), "hunk 1 edit must be gone");
    assert!(after.contains("LINE18"), "hunk 2 must survive the revert");
}

/// A single hunk with repeated context still stages at its HEAD line and
/// reverts at its shifted working-tree line.
#[test]
fn a_single_hunk_stages_and_reverts_at_its_own_lines() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    let head: String = (0..12)
        .map(|i| if i % 2 == 0 { "a\n" } else { "c\n" })
        .collect();
    std::fs::write(p.join("f.txt"), &head).unwrap();
    git_in(p, &["add", "f.txt"]);
    git_in(p, &["commit", "-qm", "f"]);
    let mut work: Vec<&str> = head.lines().collect();
    work.insert(9, "cz");
    for _ in 0..3 {
        work.insert(0, "top");
    }
    let work_text = work.join("\n") + "\n";
    std::fs::write(p.join("f.txt"), &work_text).unwrap();
    let patch = "--- a/f.txt\n+++ b/f.txt\n@@ -9,2 +12,3 @@\n a\n+cz\n c\n";

    apply_patch(p, patch, true, false).unwrap();
    let staged = sh_git(p, &["show", ":f.txt"]);
    let mut want: Vec<&str> = head.lines().collect();
    want.insert(9, "cz");
    assert_eq!(staged, want.join("\n") + "\n", "staged at HEAD line 9");

    git_in(p, &["reset", "-q"]);
    apply_patch(p, patch, false, true).unwrap();
    let reverted = std::fs::read_to_string(p.join("f.txt")).unwrap();
    let mut want: Vec<&str> = work_text.lines().collect();
    want.remove(12);
    assert_eq!(
        reverted,
        want.join("\n") + "\n",
        "reverted at working line 12"
    );
}

/// #1236: hunk staging stores LF under `eol=crlf` and `core.autocrlf=true`,
/// keeps CRLF when conversion is disabled, and reverting writes CRLF back to
/// the working tree.
#[test]
fn crlf_hunk_staging_and_reverting_match_git_eol_rules() {
    // `eol=crlf` attribute: index gets LF, unstage matches LF, revert keeps CRLF on disk.
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let patch = crlf_checkout_with_one_edit(root, "*.bat text eol=crlf\n", &[]);
    apply_patch(root, &patch, true, false).unwrap();
    let eol = sh_git(root, &["ls-files", "--eol", "run.bat"]);
    assert!(eol.starts_with("i/lf "), "the index blob: {eol}");
    assert_eq!(
        sh_git(root, &["status", "--porcelain", "run.bat"]),
        "M  run.bat\n",
        "nothing is left unstaged"
    );
    apply_patch(root, &patch, true, true).unwrap();
    assert_eq!(sh_git(root, &["diff", "--cached"]), "");
    apply_patch(root, &patch, false, true).unwrap();
    assert_eq!(
        std::fs::read(root.join("run.bat")).unwrap(),
        b"echo one\r\necho two\r\necho three\r\necho four\r\n"
    );

    // `core.autocrlf = true`: index gets LF.
    let tmp = TempDir::new().unwrap();
    let patch = crlf_checkout_with_one_edit(tmp.path(), "", &[("core.autocrlf", "true")]);
    apply_patch(tmp.path(), &patch, true, false).unwrap();
    let eol = sh_git(tmp.path(), &["ls-files", "--eol", "run.bat"]);
    assert!(eol.starts_with("i/lf "), "the index blob: {eol}");

    // `core.autocrlf = false`: index keeps CRLF.
    let tmp = TempDir::new().unwrap();
    let patch = crlf_checkout_with_one_edit(tmp.path(), "", &[("core.autocrlf", "false")]);
    apply_patch(tmp.path(), &patch, true, false).unwrap();
    let eol = sh_git(tmp.path(), &["ls-files", "--eol", "run.bat"]);
    assert!(eol.starts_with("i/crlf "), "the index blob: {eol}");
    assert_eq!(
        sh_git(tmp.path(), &["status", "--porcelain", "run.bat"]),
        "M  run.bat\n"
    );
}

/// #1238: reading HEAD smudges filtered files, hunk staging/unstaging/reverting
/// on filtered files is refused with the filter name, and unfiltered siblings
/// still stage hunks normally.
#[test]
fn filtered_file_head_read_and_hunk_apply_guards() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    filtered_repo(root);

    assert_eq!(
        sh_git(root, &["show", "HEAD:data.txt"]).lines().next(),
        Some("ebj 1"),
        "sanity: git stores the cleaned form"
    );
    let head = read_file_at_head(root, "data.txt").unwrap();
    assert_eq!(
        head.lines().next(),
        Some("row 1"),
        "the diff compares like with like"
    );
    let patch = head_vs_work_patch(root, "data.txt");
    assert_eq!(
        changed_lines(&patch),
        ["-row 5", "+row FIVE"],
        "a one-line edit is a one-line change: {patch}"
    );

    let before_index = sh_git(root, &["show", ":data.txt"]);
    let err = apply_patch(root, &patch, true, false).unwrap_err();
    assert_eq!(
        err,
        "data.txt uses the rot13 filter: stage the whole file, not a part"
    );
    assert_eq!(
        sh_git(root, &["show", ":data.txt"]),
        before_index,
        "index untouched"
    );
    let err = apply_patch(root, &patch, true, true).unwrap_err();
    assert!(
        err.contains("unstage the whole file"),
        "unstaging is refused too: {err}"
    );
    let err = apply_patch(root, &patch, false, true).unwrap_err();
    assert_eq!(
        err,
        "data.txt uses the rot13 filter: discard the whole file, not a part"
    );
    assert!(
        std::fs::read_to_string(root.join("data.txt"))
            .unwrap()
            .contains("row FIVE\n"),
        "the working file is untouched"
    );

    let plain_patch = head_vs_work_patch(root, "notes.md");
    apply_patch(root, &plain_patch, true, false).unwrap();
    assert!(sh_git(root, &["diff", "--cached"]).contains("+row FIVE"));
}

/// #1338: past revisions, index stages, and timeline diffs smudge filtered
/// files while unfiltered files stay bit-for-bit identical to git's output.
#[test]
fn filtered_and_unfiltered_history_and_timeline_diffs() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    filtered_history(root);

    let past = read_file_at_rev(root, "HEAD~1", "data.txt").unwrap();
    assert!(past.starts_with("row 1\n"), "{past}");
    assert!(past.contains("row 5\n") && !past.contains("FIVE"), "{past}");
    let now = read_file_at_rev(root, "HEAD", "data.txt").unwrap();
    assert!(now.contains("row FIVE\n"), "{now}");
    assert_eq!(
        read_file_at_stage(root, "data.txt", 0).unwrap(),
        now,
        "an index stage reads through the filter too"
    );

    let head_hash = git_in(root, &["rev-parse", "--short", "HEAD"]);
    let raw = show_commit_file_diff(root, &head_hash, "data.txt").unwrap();
    assert!(
        raw.starts_with("commit ") && raw.contains("    Rename row 5\n\ndiff --git"),
        "the commit header an unfiltered file's diff carries: {raw}"
    );
    assert_eq!(
        changed_lines(&raw),
        ["-row 5", "+row FIVE"],
        "the content change, not the stored form's: {raw}"
    );

    let first_hash = git_in(root, &["rev-parse", "--short", "HEAD~1"]);
    let added = show_commit_file_diff(root, &first_hash, "data.txt").unwrap();
    let lines = changed_lines(&added);
    assert_eq!(lines.len(), 12, "{added}");
    assert_eq!(lines[0], "+row 1");

    // Unfiltered sibling reads and diffs identically to git.
    assert_eq!(path_filter(root, "notes.md"), None, "precondition");
    assert_eq!(
        read_file_at_rev(root, "HEAD~1", "notes.md").unwrap(),
        sh_git(root, &["show", "HEAD~1:notes.md"])
    );
    assert_eq!(
        show_commit_file_diff(root, &head_hash, "notes.md").unwrap(),
        app_git_out(root, &["show", &head_hash, "--", "notes.md"]),
        "an unfiltered file keeps git's own diff, commit header and all"
    );
    assert!(sh_git(root, &["show", "HEAD~1:data.txt"]).starts_with("ebj 1"));
}

/// #1238: filter drivers named like `check-attr` states (`set`, `unset`,
/// `unspecified`) still resolve when configured, whereas bare/unset attributes
/// without drivers name no filter.
#[test]
fn filter_attribute_driver_resolution_handles_special_and_unset_names() {
    for name in ["set", "unset", "unspecified"] {
        let tmp = TempDir::new().unwrap();
        filtered_repo_with(tmp.path(), name);
        assert_eq!(path_filter(tmp.path(), "data.txt").as_deref(), Some(name));
        let head = read_file_at_head(tmp.path(), "data.txt").unwrap();
        assert_eq!(head.lines().next(), Some("row 1"), "{name}");
        let patch = head_vs_work_patch(tmp.path(), "data.txt");
        let err = apply_patch(tmp.path(), &patch, true, false).unwrap_err();
        assert!(err.contains(&format!("the {name} filter")), "{err}");
    }

    let tmp = TempDir::new().unwrap();
    filtered_repo(tmp.path());
    std::fs::write(
        tmp.path().join(".gitattributes"),
        "*.txt filter=rot13\nbare.md filter\noff.md -filter\n",
    )
    .unwrap();
    assert_eq!(path_filter(tmp.path(), "bare.md"), None);
    assert_eq!(path_filter(tmp.path(), "off.md"), None);
    assert_eq!(path_filter(tmp.path(), "notes.md"), None);
    assert_eq!(
        path_filter(tmp.path(), "data.txt").as_deref(),
        Some("rot13")
    );
}

// --- Status queries, ignored rules, changes & repository discovery -------

/// `query` reports outside-repo, clean unborn-branch, and dirty states.
#[test]
fn query_reports_outside_fresh_and_dirty_repo_states() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();

    let outside = query(p);
    assert!(!outside.in_repo);
    assert!(outside.branch.is_none());
    assert!(!outside.dirty);
    assert!(outside.ignored.is_empty());

    init_empty_repo(p);
    let fresh = query(p);
    assert!(fresh.in_repo);
    assert_eq!(fresh.branch.as_deref(), Some("main"));
    assert!(!fresh.dirty);

    std::fs::write(p.join("hello.txt"), "hi").unwrap();
    let dirty = query(p);
    assert!(dirty.in_repo);
    assert!(dirty.dirty);
}

/// `query` collects ignored files (preserving leading spaces and collapsing
/// ignored directories while leaving non-ignored parent folders ungreyed) and
/// `is_ignored` matches single-path rules.
#[test]
fn query_and_is_ignored_handle_rules_dirs_and_leading_spaces() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_empty_repo(p);
    std::fs::write(p.join(".gitignore"), "*.log\nbuild/\n").unwrap();
    std::fs::write(p.join(" leading.log"), "").unwrap();
    std::fs::write(p.join("app.log"), "").unwrap();
    std::fs::write(p.join("zz.log"), "").unwrap();
    std::fs::write(p.join("keep.txt"), "").unwrap();
    std::fs::create_dir(p.join("build")).unwrap();
    std::fs::write(p.join("build/out.txt"), "").unwrap();
    std::fs::create_dir(p.join("logs")).unwrap();
    std::fs::write(p.join("logs/app.log"), "").unwrap();

    let s = query(p);
    assert!(
        s.ignored.contains(&p.join(" leading.log")),
        "leading space belongs to the filename; got {:?}",
        s.ignored
    );
    assert!(s.ignored.contains(&p.join("app.log")));
    assert!(s.ignored.contains(&p.join("zz.log")));
    assert!(
        s.ignored.contains(&p.join("build")),
        "a fully-ignored directory collapses to one entry"
    );
    assert!(
        !s.ignored.contains(&p.join("build/out.txt")),
        "children of a collapsed ignored dir are not enumerated"
    );
    assert!(
        s.ignored.contains(&p.join("logs/app.log")),
        "the ignored file inside an unignored dir is still reported"
    );
    assert!(
        !s.ignored.contains(&p.join("logs")),
        "no rule matches `logs` itself, so it must not be greyed"
    );
    assert!(!s.ignored.contains(&p.join("keep.txt")));
    assert!(!s.ignored.contains(&p.join(".gitignore")));

    assert!(is_ignored(p, &p.join("a.log")));
    assert!(
        is_ignored(p, &p.join("build/deep/gen.rs")),
        "under an ignored dir"
    );
    assert!(!is_ignored(p, &p.join("src/lib.rs")));
    let bare = TempDir::new().unwrap();
    assert!(
        !is_ignored(bare.path(), &bare.path().join("a.log")),
        "no repo"
    );
}

/// `git_raw` streams stdin on its own thread so a ~1 MB `check-ignore`
/// payload past both pipe buffers never deadlocks.
#[test]
fn git_raw_does_not_deadlock_on_a_payload_past_the_pipe_buffer() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_empty_repo(p);
    std::fs::write(p.join(".gitignore"), "*.log\n").unwrap();
    let n = 20_000;
    let mut payload = Vec::new();
    for i in 0..n {
        payload.extend_from_slice(
            format!("padded-name-to-widen-the-pipe-payload-{i:06}.log").as_bytes(),
        );
        payload.push(0);
    }
    let out = git_raw(p, &["check-ignore", "-z", "--stdin"], Some(&payload)).unwrap_or_default();
    let got = out.split(|b| *b == 0).filter(|s| !s.is_empty()).count();
    assert_eq!(
        got, n,
        "every path must come back instead of stalling on a full pipe"
    );
}

/// #2593: the change list's line counts never rewrite git's index. A file
/// whose timestamp changed but whose bytes did not leaves the index's stat
/// data out of date, and a plain `git diff` writes the refreshed index
/// back, taking `index.lock` from under the user's own git commands,
/// whatever `GIT_OPTIONAL_LOCKS` says.
#[test]
fn the_change_list_never_rewrites_a_stale_index() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    std::fs::write(p.join("edited.txt"), "one\n").unwrap();
    std::fs::write(p.join("touched.txt"), "same\n").unwrap();
    git_in(p, &["add", "."]);
    git_in(p, &["commit", "-qm", "two files"]);
    let stamp = || {
        std::fs::metadata(p.join(".git/index"))
            .unwrap()
            .modified()
            .unwrap()
    };
    let before = stamp();
    std::fs::write(p.join("edited.txt"), "one\ntwo\n").unwrap();
    std::fs::File::options()
        .write(true)
        .open(p.join("touched.txt"))
        .unwrap()
        .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600))
        .unwrap();
    let entries = query_changes(p);
    assert_eq!(stamp(), before, "reading the change list rewrote the index");
    let edited = entries
        .iter()
        .find(|e| e.path == "edited.txt")
        .expect("the edit is listed");
    assert_eq!((edited.additions, edited.deletions), (1, 0));
    assert!(
        entries.iter().all(|e| e.path != "touched.txt"),
        "a file with the same bytes is not a change: {entries:?}"
    );
}

/// #1164 & #1279: `query_changes` skips ignored folders, enumerates each file
/// in a new untracked folder with line counts, and counts edited lines on
/// staged renames.
#[test]
fn query_changes_counts_renames_untracked_dirs_and_skips_ignored() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    std::fs::write(p.join(".gitignore"), "build/\n").unwrap();
    std::fs::create_dir_all(p.join("src")).unwrap();
    std::fs::write(p.join("src/old.rs"), "l1\nl2\nl3\nl4\nl5\n").unwrap();
    git_in(p, &["add", "."]);
    git_in(p, &["commit", "-qm", "setup"]);

    // Ignored folders never list under `-uall`.
    std::fs::create_dir_all(p.join("build/out")).unwrap();
    std::fs::write(p.join("build/out/a.o"), "x").unwrap();
    assert!(query_changes(p).is_empty());
    assert_eq!(query(p).changed_count, 0);

    // New untracked folder lists each file with line counts.
    std::fs::create_dir_all(p.join("src/billing")).unwrap();
    std::fs::write(
        p.join("src/billing/invoice.py"),
        "def invoice(total):\n    return round(total * 1.2, 2)\n",
    )
    .unwrap();
    std::fs::write(p.join("src/billing/tax.py"), "RATE = 0.2\n").unwrap();
    let entries = query_changes(p);
    let untracked: Vec<(&str, usize)> = entries
        .iter()
        .filter(|e| e.kind == ChangeKind::Untracked)
        .map(|e| (e.path.as_str(), e.additions))
        .collect();
    assert_eq!(
        untracked,
        [("src/billing/invoice.py", 2), ("src/billing/tax.py", 1)]
    );
    assert_eq!(query(p).changed_count, 2, "the badge counts files too");

    // Staged rename + edit counts its changed lines under the destination name.
    git_in(p, &["mv", "src/old.rs", "src/new.rs"]);
    std::fs::write(p.join("src/new.rs"), "EDITED\nl2\nl3\nl4\nl5\n").unwrap();
    git_in(p, &["add", "src/new.rs"]);
    let entries = query_changes(p);
    let renamed = entries
        .iter()
        .find(|e| e.path == "src/new.rs")
        .expect("the rename is listed under its new name");
    assert_eq!((renamed.additions, renamed.deletions), (1, 1));
}

/// #1513, end to end over the issue's repro: modified, staged and
/// untracked files are decorated from a real `git status`, and the
/// unchanged file is not.
#[test]
fn query_decorates_changed_files_and_their_folders() {
    use GitDecoration as D;
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    std::fs::create_dir_all(p.join("sub")).unwrap();
    for f in ["a.py", "b.py", "sub/e.py"] {
        std::fs::write(p.join(f), "x = 1\n").unwrap();
    }
    init_repo_with_commit(p);
    std::fs::write(p.join("a.py"), "x = 1\ny = 2\n").unwrap();
    std::fs::write(p.join("sub/e.py"), "x = 1\ny = 2\n").unwrap();
    std::fs::write(p.join("c.py"), "new = 1\n").unwrap();
    std::fs::write(p.join("d.py"), "staged = 1\n").unwrap();
    git_in(p, &["add", "d.py"]);
    let st = query(p);
    let at = |f: &str| st.decorations.get(&p.join(f)).copied();
    assert_eq!(at("a.py"), Some(D::Modified));
    assert_eq!(at("sub/e.py"), Some(D::Modified));
    assert_eq!(at("sub"), Some(D::Modified));
    assert_eq!(at("c.py"), Some(D::Untracked));
    assert_eq!(at("d.py"), Some(D::Added));
    assert_eq!(at("b.py"), None, "an unchanged file is not decorated");
}

/// From a subdirectory workspace, `repo_toplevel`, `query`, and `query_changes`
/// resolve against the repository root (and `repo_toplevel` is `None` outside).
#[test]
fn subdir_query_and_toplevel_resolve_against_repo_root() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    let sub = p.join("crates").join("foo");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(p.join("notes.txt"), "one\ntwo\nthree\n").unwrap();

    let top = repo_toplevel(&sub).expect("a repo subdirectory resolves to its toplevel");
    assert_eq!(top.canonicalize().unwrap(), p.canonicalize().unwrap());

    let status = query(&sub);
    assert!(status.in_repo);
    assert_eq!(
        status
            .repo_root
            .as_ref()
            .expect("the status carries the discovered toplevel")
            .canonicalize()
            .unwrap(),
        p.canonicalize().unwrap(),
    );

    let entries = query_changes(&sub);
    let notes = entries
        .iter()
        .find(|e| e.path == "notes.txt")
        .expect("porcelain reports the toplevel file from a subdir workspace");
    assert_eq!(
        notes.additions, 3,
        "untracked line counts join porcelain paths against the toplevel"
    );

    let outside = TempDir::new().unwrap();
    assert_eq!(repo_toplevel(outside.path()), None);
}

/// `child_repos` finds sorted depth-1 repos (including `.git` worktree files),
/// skips hidden and deeper dirs, and returns empty for repo-free or missing paths.
#[test]
fn child_repos_finds_depth_one_repos_and_handles_empty_or_missing() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    for d in ["web", "api", "plain", ".hidden", "deep/inner"] {
        std::fs::create_dir_all(p.join(d)).unwrap();
    }
    assert!(child_repos(&p.join("plain")).is_empty());
    assert!(child_repos(&p.join("gone")).is_empty());

    init_repo_with_commit(&p.join("web"));
    init_repo_with_commit(&p.join("api"));
    init_repo_with_commit(&p.join(".hidden"));
    init_repo_with_commit(&p.join("deep/inner"));
    std::fs::write(p.join("worktree_file_dir_marker"), "").unwrap();
    std::fs::create_dir(p.join("wt")).unwrap();
    std::fs::write(p.join("wt/.git"), "gitdir: /elsewhere\n").unwrap();
    assert_eq!(
        child_repos(p),
        [p.join("api"), p.join("web"), p.join("wt")],
        "sorted, depth 1, hidden skipped, a .git file counts"
    );
}

// --- Prepared messages & commit templates --------------------------------

/// #1282: `prepared_message` reads `SQUASH_MSG` and `MERGE_MSG` (with
/// `MERGE_MSG` winning), drops comments, and yields `None` when empty.
#[test]
fn prepared_message_reads_merge_and_squash_messages_and_drops_comments() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    assert_eq!(query(p).prepared_message, None, "no merge, no message");

    std::fs::write(p.join(".git/MERGE_MSG"), "# Conflicts:\n#\tf.txt\n\n").unwrap();
    assert_eq!(
        query(p).prepared_message,
        None,
        "only comments is no message"
    );
    std::fs::remove_file(p.join(".git/MERGE_MSG")).unwrap();

    std::fs::write(
        p.join(".git/SQUASH_MSG"),
        "Squashed commit of the following:\n\ncommit abc\n",
    )
    .unwrap();
    assert_eq!(
        query(p).prepared_message.as_deref(),
        Some("Squashed commit of the following:\n\ncommit abc")
    );

    std::fs::write(
        p.join(".git/MERGE_MSG"),
        "Merge branch 'other'\n\n# Conflicts:\n#\tf.txt\n",
    )
    .unwrap();
    assert_eq!(
        query(p).prepared_message.as_deref(),
        Some("Merge branch 'other'")
    );
}

/// #1620: `commit.template` resolves relative (including from subdirs) and
/// absolute paths, respects `core.commentChar` (custom and `auto`), ignores
/// missing or comment-only files, and yields to `MERGE_MSG`.
#[test]
fn commit_template_respects_paths_comment_char_and_merge_precedence() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);

    git_in(p, &["config", "commit.template", "nope.txt"]);
    assert_eq!(query(p).prepared_message, None);

    let only = p.join("only-comments.txt");
    std::fs::write(&only, "# write something\n\n").unwrap();
    git_in(p, &["config", "commit.template", only.to_str().unwrap()]);
    assert_eq!(query(p).prepared_message, None);

    let abs = p.join("abs.txt");
    std::fs::write(&abs, "Ticket: \n").unwrap();
    git_in(p, &["config", "commit.template", abs.to_str().unwrap()]);
    assert_eq!(query(p).prepared_message.as_deref(), Some("Ticket:"));

    std::fs::write(
        p.join(".gitmessage"),
        "PROJ-: \n\nWhy:\n\n# Subject: PROJ-<ticket>: <summary>, at most 50 characters\n",
    )
    .unwrap();
    git_in(p, &["config", "commit.template", ".gitmessage"]);
    assert_eq!(query(p).prepared_message.as_deref(), Some("PROJ-:\n\nWhy:"));
    std::fs::create_dir(p.join("sub")).unwrap();
    assert_eq!(
        query(&p.join("sub")).prepared_message.as_deref(),
        Some("PROJ-:\n\nWhy:"),
        "relative to the top level, not the folder croft is in"
    );

    std::fs::write(p.join(".gitmessage"), "#42: \n; helper text\n").unwrap();
    git_in(p, &["config", "core.commentChar", ";"]);
    assert_eq!(query(p).prepared_message.as_deref(), Some("#42:"));

    git_in(p, &["config", "core.commentChar", "auto"]);
    assert_eq!(
        query(p).prepared_message.as_deref(),
        Some("#42:\n; helper text")
    );

    std::fs::write(p.join(".git/MERGE_MSG"), "Merge branch 'other'\n").unwrap();
    assert_eq!(
        query(p).prepared_message.as_deref(),
        Some("Merge branch 'other'")
    );
}

// --- Staging, unstaging & discarding -------------------------------------

/// `stage_paths`, `unstage_paths`, `unstage_path`, `stage_all`, and
/// `unstage_all` treat bracketed paths literally and round-trip the index.
#[test]
fn staging_and_unstaging_paths_and_all_round_trip_the_index() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);

    assert!(unstage_paths(p, &[]).is_ok());

    std::fs::create_dir(p.join("pages")).unwrap();
    std::fs::write(p.join("pages/[id].tsx"), "a").unwrap();
    std::fs::write(p.join("pages/i.tsx"), "b").unwrap();
    stage_paths(p, &[String::from("pages/[id].tsx")]).unwrap();
    assert_eq!(
        git_in(p, &["diff", "--cached", "--name-only"]),
        "pages/[id].tsx"
    );
    unstage_paths(p, &[String::from("pages/[id].tsx")]).unwrap();
    assert_eq!(git_in(p, &["diff", "--cached", "--name-only"]), "");

    std::fs::write(p.join("seed.txt"), "one\ntwo\nthree\n").unwrap();
    git_in(p, &["add", "seed.txt"]);
    assert!(is_staged(p, "seed.txt"));
    unstage_path(p, "seed.txt").expect("unstage_path must succeed");
    assert!(!is_staged(p, "seed.txt"));

    stage_all(p).expect("stage_all");
    assert!(is_staged(p, "seed.txt"));
    assert!(
        is_staged(p, "pages/i.tsx"),
        "untracked file is staged by -A"
    );
    unstage_all(p).expect("unstage_all");
    assert!(!is_staged(p, "seed.txt"));
    assert!(!is_staged(p, "pages/i.tsx"));
}

/// `discard_path` preserves staged parts of tracked files and ignored files
/// inside untracked folders; `discard_all_tracked` preserves untracked files.
#[test]
fn discard_path_and_discard_all_preserve_staged_ignored_and_untracked_files() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    std::fs::write(p.join(".gitignore"), ".env\n").unwrap();
    git_in(p, &["add", ".gitignore"]);
    git_in(p, &["commit", "-qm", "ignore"]);

    // Discarding an unstaged Changes row restores from the index, keeping staged work.
    std::fs::write(p.join("seed.txt"), "staged\n").unwrap();
    git_in(p, &["add", "seed.txt"]);
    std::fs::write(p.join("seed.txt"), "staged\nunstaged\n").unwrap();
    discard_path(p, "seed.txt", false, false).unwrap();
    assert_eq!(
        std::fs::read_to_string(p.join("seed.txt")).unwrap(),
        "staged\n"
    );
    assert_eq!(git_in(p, &["diff", "--cached", "--name-only"]), "seed.txt");

    // Unstage then discard all tracked edits while preserving an untracked file.
    unstage_all(p).unwrap();
    std::fs::write(p.join("scratch.txt"), "keep me").unwrap();
    discard_all_tracked(p).expect("discard_all_tracked");
    assert_eq!(
        std::fs::read_to_string(p.join("seed.txt")).unwrap(),
        "one\ntwo\n"
    );
    assert!(p.join("scratch.txt").exists());

    // Discarding an untracked folder removes untracked files but keeps ignored ones.
    std::fs::create_dir(p.join("app")).unwrap();
    std::fs::write(p.join("app/new.rs"), "x").unwrap();
    std::fs::write(p.join("app/.env"), "SECRET=1").unwrap();
    discard_path(p, "app/", true, false).unwrap();
    assert!(!p.join("app/new.rs").exists());
    assert!(
        p.join("app/.env").exists(),
        "an ignored file is not the discard's to delete"
    );
}

// --- Committing, smart-commit guards, conflict guards & undo commit ------

/// #965: `commit` rejects blank messages, commits only the index when anything
/// is staged, and falls back to smart-committing all tracked edits when empty;
/// `commit_staged` commits only the index.
#[test]
fn commit_and_commit_staged_respect_staged_vs_smart_commit() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    repo_with_two_edits(p);

    assert!(commit(p, "").is_err());
    assert!(commit(p, "   \n").is_err());

    // With something staged, `commit` takes only the index.
    git_in(p, &["add", "seed.txt"]);
    let summary = commit(p, "ready part").expect("commit");
    assert!(
        summary.contains("ready part") || summary.contains("main"),
        "summary was: {summary}"
    );
    assert_eq!(git_in(p, &["show", "HEAD:seed.txt"]), "one\ntwo\nready");
    assert_eq!(git_in(p, &["show", "HEAD:wip.txt"]), "draft");
    assert_eq!(
        std::fs::read_to_string(p.join("wip.txt")).unwrap(),
        "draft\nnot ready\n"
    );
    assert_eq!(git_in(p, &["diff", "--name-only"]), "wip.txt");

    // `commit_staged` commits only staged changes, leaving untracked files pending.
    std::fs::write(p.join("seed.txt"), "one\ntwo\nstaged\n").unwrap();
    std::fs::write(p.join("other.txt"), "unstaged").unwrap();
    git_in(p, &["add", "seed.txt"]);
    commit_staged(p, "only staged").expect("commit_staged");
    assert!(query_changes(p).iter().any(|e| e.path == "other.txt"));

    // With nothing staged, `commit` smart-commits every tracked edit and leaves untracked files.
    std::fs::write(p.join("seed.txt"), "one\ntwo\nboth\n").unwrap();
    commit(p, "everything").expect("smart commit");
    assert_eq!(git_in(p, &["show", "HEAD:seed.txt"]), "one\ntwo\nboth");
    assert_eq!(git_in(p, &["show", "HEAD:wip.txt"]), "draft\nnot ready");
    assert_eq!(git_in(p, &["status", "--porcelain"]), "?? other.txt");
    std::fs::remove_file(p.join("other.txt")).unwrap();
    assert!(query_changes(p).is_empty());
}

/// GIT_TERMINAL_PROMPT and a null stdin are checked too, but the session
/// is what tells: a test runner has no terminal to hand on and may set
/// GIT_TERMINAL_PROMPT=0 itself, while a hook still in croft's session
/// can open croft's `/dev/tty`.
#[cfg(target_os = "linux")]
#[test]
fn commit_never_offers_its_hooks_the_terminal() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_empty_repo(p);
    std::fs::write(p.join("f.txt"), "one\n").unwrap();
    git_in(p, &["add", "f.txt"]);
    git_in(p, &["commit", "-qm", "init"]);
    let hook = p.join(".git/hooks/pre-commit");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(
        &hook,
        "#!/bin/sh\necho \"prompt=$GIT_TERMINAL_PROMPT\" > seen\n\
         if [ -t 0 ]; then echo stdin=tty >> seen; else echo stdin=none >> seen; fi\n\
         if [ \"$(cut -d' ' -f6 /proc/$$/stat)\" = \"$(cat croft_sid)\" ]; \
         then echo session=croft >> seen; else echo session=own >> seen; fi\n",
    )
    .unwrap();
    // SAFETY: getsid(0) only reads the calling process's session id.
    let sid = unsafe { libc::getsid(0) };
    std::fs::write(p.join("croft_sid"), sid.to_string()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(p.join("f.txt"), "two\n").unwrap();
    commit(p, "two").unwrap();
    assert_eq!(
        std::fs::read_to_string(p.join("seen")).unwrap(),
        "prompt=0\nstdin=none\nsession=own\n"
    );
}

/// #965: `has_staged_changes` resists `diff.relative`, `diff.external` +
/// `diff.trustExitCode`, and `diff.ignoreSubmodules=all` so `commit` never
/// sweeps unstaged edits into a staged commit.
#[test]
fn has_staged_changes_resists_diff_config_overrides() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    repo_with_two_edits(p);
    let sub = p.join("sub");
    std::fs::create_dir(&sub).unwrap();

    // Subdirectory root + `diff.relative = true`.
    git_in(p, &["config", "diff.relative", "true"]);
    git_in(p, &["add", "seed.txt"]);
    assert_eq!(has_staged_changes(&sub), Ok(true));
    commit(&sub, "sub staged").expect("commit from sub");
    assert_eq!(git_in(p, &["show", "HEAD:wip.txt"]), "draft");
    git_in(p, &["config", "--unset", "diff.relative"]);

    // Trusted external diff returning 0 ("equal").
    std::fs::write(p.join("seed.txt"), "one\ntwo\next\n").unwrap();
    git_in(p, &["add", "seed.txt"]);
    git_in(p, &["config", "diff.external", "true"]);
    git_in(p, &["config", "diff.trustExitCode", "true"]);
    assert_eq!(has_staged_changes(p), Ok(true));
    commit(p, "ext diff").expect("commit with diff.external");
    assert_eq!(git_in(p, &["show", "HEAD:wip.txt"]), "draft");
    git_in(p, &["config", "--unset", "diff.external"]);
    git_in(p, &["config", "--unset", "diff.trustExitCode"]);

    // Staged gitlink under `diff.ignoreSubmodules = all`.
    git_in(p, &["config", "diff.ignoreSubmodules", "all"]);
    let head = git_in(p, &["rev-parse", "HEAD"]);
    git_in(
        p,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{head},lib"),
        ],
    );
    assert_eq!(has_staged_changes(p), Ok(true));
    commit(p, "bump lib").expect("commit submodule bump");
    assert_eq!(git_in(p, &["show", "HEAD:wip.txt"]), "draft");
}

/// #989: during a conflicted merge, commits and marker-bearing staging (even
/// from subdirs or under `diff.relative`) are refused while unrelated subdir
/// files still stage; resolving the markers lets staging and committing finish.
#[test]
fn conflicted_merge_refuses_commit_and_marker_staging_until_resolved() {
    let tmp = repo_in_a_conflicted_merge();
    let p = tmp.path();
    let before = git_in(p, &["rev-parse", "HEAD"]);

    // Commit variants are all refused while unmerged paths remain.
    let err = commit(p, "Merge hotfix").expect_err("commit must refuse");
    assert!(
        err.contains("Resolve 1 merge conflict (README.md)"),
        "{err}"
    );
    assert!(commit_staged(p, "Merge hotfix").is_err());
    assert!(commit_amend(p, "amended").is_err());
    assert!(commit_amend_no_edit(p).is_err());
    assert_eq!(git_in(p, &["rev-parse", "HEAD"]), before);
    assert_eq!(unmerged_paths(p), ["README.md"]);
    assert!(p.join(".git/MERGE_HEAD").exists());

    // From a subdirectory: Stage All refuses, staging a sibling file succeeds,
    // and `diff.relative` cannot hide the conflict above the subdir.
    let sub = p.join("sub");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("notes.txt"), "todo\n").unwrap();
    assert!(stage_all(&sub).is_err());
    stage_path(&sub, "notes.txt").expect("unrelated file stages");
    git_in(p, &["config", "diff.relative", "true"]);
    assert_eq!(unmerged_paths(&sub), ["README.md"]);
    assert!(refuse_unmerged(&sub).is_err());
    git_in(p, &["config", "--unset", "diff.relative"]);

    // Staging the conflicted file with markers still present is refused.
    assert_eq!(
        stage_all(p).expect_err("Stage All must refuse"),
        "README.md still has conflict markers: resolve it before staging"
    );
    let err = stage_path(p, "README.md").expect_err("stage_path must refuse");
    assert!(
        err.contains("README.md still has conflict markers"),
        "{err}"
    );
    assert_eq!(unmerged_paths(p), ["README.md"]);

    // Once resolved, staging and committing produce a 2-parent merge commit.
    std::fs::write(
        p.join("README.md"),
        "# Orders\n\nRun `uv run -m pricing`.\n",
    )
    .unwrap();
    stage_all(p).expect("a resolved conflict stages");
    assert!(unmerged_paths(p).is_empty());
    commit(p, "Merge hotfix").expect("a resolved merge commits");
    let parents = git_in(p, &["rev-list", "--parents", "-n1", "HEAD"]);
    assert_eq!(
        parents.split_whitespace().count(),
        3,
        "a merge commit with two parents"
    );

    // Ordinary edits outside a merge have no unmerged paths and commit cleanly.
    std::fs::write(p.join("README.md"), "edited\n").unwrap();
    assert!(unmerged_paths(p).is_empty());
    commit(p, "edit").expect("ordinary commit goes through");
}

/// #989: conflict-marker detection via git handles non-UTF-8 files and
/// custom `conflict-marker-size` gitattributes.
#[test]
fn conflict_marker_scan_handles_non_utf8_and_custom_marker_size() {
    let tmp = repo_in_a_conflicted_merge();
    let p = tmp.path();

    // Non-UTF-8 Latin-1 file still refuses staging when markers are present.
    std::fs::write(
        p.join("README.md"),
        b"# Caf\xe9\n<<<<<<< HEAD\nuv\n=======\npython -m\n>>>>>>> hotfix\n",
    )
    .unwrap();
    assert!(stage_all(p).is_err());
    assert_eq!(unmerged_paths(p), ["README.md"]);

    // Custom 10-character conflict markers from `.gitattributes`.
    std::fs::write(
        p.join(".gitattributes"),
        "README.md conflict-marker-size=10\n",
    )
    .unwrap();
    run_mutation(p, &["checkout", "--conflict=merge", "--", "README.md"]).unwrap();
    let text = std::fs::read_to_string(p.join("README.md")).unwrap();
    assert!(text.contains("<<<<<<<<<< ours"), "{text}");
    assert!(stage_path(p, "README.md").is_err());
}

/// #989 negative: a doc that already showed a conflict-marker example on both
/// sides still stages once its real conflict is resolved.
#[test]
fn a_resolved_file_that_shows_a_marker_example_both_sides_had_stages() {
    let tmp = TempDir::new().unwrap();
    let script = r#"set -e
git init -q -b main && git config user.email a@b && git config user.name a
printf 'Example:\n<<<<<<< HEAD\nmine\n=======\nyours\n>>>>>>> br\n\nRun `python pricing.py`.\n' > GUIDE.md && git add . && git commit -qm init
git checkout -qb hotfix && sed 's/python pricing.py/python -m pricing/' GUIDE.md > g.tmp && mv g.tmp GUIDE.md && git commit -qam fix
git checkout -q main && sed 's/python pricing.py/uv run pricing.py/' GUIDE.md > g.tmp && mv g.tmp GUIDE.md && git commit -qam uv
! git merge -q hotfix >/dev/null 2>&1
sed -n '1,7p' GUIDE.md > g.tmp && echo 'Run `uv run -m pricing`.' >> g.tmp && mv g.tmp GUIDE.md"#;
    let out = Command::new("sh")
        .args(["-c", script])
        .current_dir(tmp.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let p = tmp.path();
    assert_eq!(unmerged_paths(p), ["GUIDE.md"]);
    stage_all(p).expect("the example both sides had is not a conflict");
    assert!(unmerged_paths(p).is_empty());
}

/// #1350: `undo_last_commit` soft-resets to parent, turns the root commit
/// into an unborn staged branch, and refuses when no commit remains.
#[test]
fn undo_last_commit_steps_back_to_root_and_refuses_unborn() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    let parent = git_in(p, &["rev-parse", "HEAD"]);
    std::fs::write(p.join("b.txt"), "b\n").unwrap();
    git_in(p, &["add", "b.txt"]);
    git_in(p, &["commit", "-q", "-m", "Add b\n\nWith a body."]);

    assert_eq!(undo_last_commit(p).as_deref(), Ok("Add b\n\nWith a body."));
    assert_eq!(git_in(p, &["rev-parse", "HEAD"]), parent);
    assert_eq!(git_in(p, &["diff", "--cached", "--name-only"]), "b.txt");
    assert_eq!(std::fs::read_to_string(p.join("b.txt")).unwrap(), "b\n");

    // Clear `b.txt` then undo the root commit -> unborn `main` with `seed.txt` staged.
    git_in(p, &["rm", "-fq", "b.txt"]);
    assert_eq!(undo_last_commit(p).as_deref(), Ok("init"));
    let head = test_git_command()
        .arg("-C")
        .arg(p)
        .args(["rev-parse", "--verify", "-q", "HEAD"])
        .output()
        .unwrap();
    assert!(!head.status.success(), "the branch is unborn");
    assert_eq!(git_in(p, &["symbolic-ref", "--short", "HEAD"]), "main");
    assert_eq!(git_in(p, &["diff", "--cached", "--name-only"]), "seed.txt");

    // With no commit left, undo says so.
    let err = undo_last_commit(p).unwrap_err();
    assert!(err.contains("no commit"), "{err}");
}

/// #1350 negatives: `undo_last_commit` refuses during a merge or on a detached
/// root commit, leaving HEAD intact.
#[test]
fn undo_last_commit_refuses_during_merge_and_detached_root() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    let head = git_in(p, &["rev-parse", "HEAD"]);

    std::fs::write(p.join(".git/MERGE_HEAD"), format!("{head}\n")).unwrap();
    let err = undo_last_commit(p).unwrap_err();
    assert!(err.contains("merge"), "{err}");
    assert_eq!(git_in(p, &["rev-parse", "HEAD"]), head);
    std::fs::remove_file(p.join(".git/MERGE_HEAD")).unwrap();

    git_in(p, &["checkout", "-q", "--detach"]);
    let err = undo_last_commit(p).unwrap_err();
    assert!(err.contains("detached"), "{err}");
    assert!(p.join(".git/HEAD").exists());
    assert_eq!(git_in(p, &["rev-parse", "HEAD"]), head);
}

/// #1350 negative: in a shallow checkout HEAD~1 is missing but the
/// commit has a parent; deleting the ref would drop the branch tip.
#[test]
fn undo_last_commit_refuses_at_a_shallow_boundary() {
    let src = TempDir::new().unwrap();
    init_repo_with_commit(src.path());
    std::fs::write(src.path().join("b.txt"), "b\n").unwrap();
    git_in(src.path(), &["add", "b.txt"]);
    git_in(src.path(), &["commit", "-q", "-m", "Add b"]);
    let tmp = TempDir::new().unwrap();
    let p = tmp.path().join("shallow");
    let url = format!("file://{}", src.path().display());
    git_in(
        tmp.path(),
        &["clone", "-q", "--depth=1", &url, p.to_str().unwrap()],
    );
    let head = git_in(&p, &["rev-parse", "HEAD"]);
    let err = undo_last_commit(&p).unwrap_err();
    assert!(err.contains("shallow"), "{err}");
    assert_eq!(git_in(&p, &["rev-parse", "HEAD"]), head);
}

/// #1350: whether HEAD is already on its upstream, so the app can warn
/// that undoing it means a force push later. No upstream is not pushed.
#[test]
fn head_on_upstream_follows_the_tracking_branch() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    assert!(!head_is_on_upstream(p), "no upstream yet");
    let remote = TempDir::new().unwrap();
    git_in(remote.path(), &["init", "-q", "--bare"]);
    git_in(
        p,
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    git_in(p, &["push", "-q", "-u", "origin", "main"]);
    assert!(head_is_on_upstream(p), "pushed");
    std::fs::write(p.join("c.txt"), "c\n").unwrap();
    git_in(p, &["add", "c.txt"]);
    git_in(p, &["commit", "-q", "-m", "local only"]);
    assert!(!head_is_on_upstream(p), "a local commit is not pushed");
    git_in(p, &["update-ref", "-d", "refs/remotes/origin/main"]);
    assert!(
        head_is_on_upstream(p),
        "an upstream whose tracking ref is missing cannot be ruled out"
    );
}

// --- Background worker loop ----------------------------------------------

/// `GitRequest::merge` collapses status/changes requests, and `git_worker_loop`
/// handles `SetRoot` (#871), `Status`, and `StatusAndChanges`.
#[test]
fn git_worker_loop_handles_set_root_status_and_changes() {
    assert_eq!(
        GitRequest::Status.merge(GitRequest::Status),
        GitRequest::Status
    );
    assert_eq!(
        GitRequest::Status.merge(GitRequest::StatusAndChanges),
        GitRequest::StatusAndChanges,
    );
    assert_eq!(
        GitRequest::StatusAndChanges.merge(GitRequest::Status),
        GitRequest::StatusAndChanges,
    );

    let tmp_no_repo = TempDir::new().unwrap();
    let tmp_repo = TempDir::new().unwrap();
    let p_repo = tmp_repo.path();
    git_in(p_repo, &["init", "-q", "-b", "feature-x"]);
    git_in(p_repo, &["config", "user.email", "a@b"]);
    git_in(p_repo, &["config", "user.name", "a"]);

    let (req_tx, req_rx) = std::sync::mpsc::channel::<GitRequest>();
    let (resp_tx, resp_rx) = std::sync::mpsc::channel::<GitResponse>();
    let initial_root = tmp_no_repo.path().to_path_buf();
    let join = std::thread::spawn(move || git_worker_loop(initial_root, req_rx, resp_tx));
    let recv = || {
        resp_rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("worker must reply within 10s")
    };

    req_tx
        .send(GitRequest::SetRoot(p_repo.to_path_buf()))
        .unwrap();
    req_tx.send(GitRequest::Status).unwrap();
    assert_eq!(recv(), GitResponse::RootSet);
    match recv() {
        GitResponse::Status(status) => {
            assert!(status.in_repo);
            assert_eq!(status.branch.as_deref(), Some("feature-x"));
        }
        other => panic!("expected Status, got {other:?}"),
    }

    std::fs::write(p_repo.join("untracked.txt"), "x").unwrap();
    req_tx.send(GitRequest::StatusAndChanges).unwrap();
    match recv() {
        GitResponse::StatusAndChanges(_, entries) => {
            assert_eq!(entries.len(), 1, "got {entries:?}");
            assert_eq!(entries[0].kind, ChangeKind::Untracked);
        }
        other => panic!("expected StatusAndChanges, got {other:?}"),
    }
    drop(req_tx);
    join.join().unwrap();
}

/// Two queued requests (`Status` + `StatusAndChanges`) coalesce into a single
/// `StatusAndChanges` response with no extra reply.
#[test]
fn git_worker_loop_coalesces_a_burst_into_one_status_and_changes_response() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_empty_repo(p);
    let (req_tx, req_rx) = std::sync::mpsc::channel::<GitRequest>();
    let (resp_tx, resp_rx) = std::sync::mpsc::channel::<GitResponse>();
    let root = p.to_path_buf();
    req_tx.send(GitRequest::Status).unwrap();
    req_tx.send(GitRequest::StatusAndChanges).unwrap();
    let join = std::thread::spawn(move || git_worker_loop(root, req_rx, resp_tx));
    let first = resp_rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("worker must reply within 10s");
    assert!(
        matches!(first, GitResponse::StatusAndChanges(_, _)),
        "burst must coalesce into one StatusAndChanges response, got {first:?}",
    );
    let second = resp_rx.recv_timeout(std::time::Duration::from_millis(200));
    assert!(
        second.is_err(),
        "coalesce must produce exactly one response per burst, got an extra {second:?}",
    );
    drop(req_tx);
    join.join().unwrap();
}

// --- Diff views & commit show --------------------------------------------

/// #1447: `diff_staged`, `diff_previous_commit`, `show_commit`, and
/// `show_commit_file_diff` exclude untracked files, ignore `diff.external` and
/// `color.* = always`, and match plain git output under default config.
#[test]
fn diff_staged_previous_commit_and_diff_config_isolation() {
    let (tmp, head) = repo_with_a_staged_edit();
    let p = tmp.path();
    std::fs::write(p.join("untracked.txt"), "z").unwrap();

    let plain_staged = diff_staged(p).expect("diff_staged");
    assert!(plain_staged.contains("+TWO"), "{plain_staged}");
    assert!(!plain_staged.contains("untracked.txt"), "{plain_staged}");
    assert_eq!(plain_staged, app_git_out(p, &["diff", "--staged"]));

    // `diff.external` does not replace the patch.
    let tool = p.join("external-diff.sh");
    std::fs::write(&tool, "#!/bin/sh\necho EXTERNAL\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    git_in(p, &["config", "diff.external", tool.to_str().unwrap()]);
    assert!(sh_git(p, &["diff", "--staged"]).contains("EXTERNAL"));
    let staged = diff_staged(p).unwrap();
    assert!(staged.starts_with("diff --git"), "{staged:?}");
    assert!(!staged.contains("EXTERNAL"), "{staged:?}");
    git_in(p, &["config", "--unset", "diff.external"]);

    // `color.ui = always` / `color.diff = always` never leak ANSI escapes.
    git_in(p, &["config", "color.ui", "always"]);
    git_in(p, &["config", "color.diff", "always"]);
    assert!(sh_git(p, &["diff", "--staged"]).contains('\x1b'));
    let staged = diff_staged(p).unwrap();
    assert!(staged.starts_with("diff --git") && !staged.contains('\x1b'));
    assert!(staged.contains("\n+TWO\n"), "{staged:?}");
    assert!(!diff_against_branch(p, &head).unwrap().contains('\x1b'));

    git_in(p, &["commit", "-qm", "two"]);
    let commit_out = show_commit(p, "HEAD").unwrap();
    assert!(commit_out.starts_with("commit ") && !commit_out.contains('\x1b'));
    assert!(
        !show_commit_file_diff(p, "HEAD", "seed.txt")
            .unwrap()
            .contains('\x1b')
    );
    let prev = diff_previous_commit(p).unwrap();
    assert!(
        prev.contains("-two") && prev.contains("+TWO") && !prev.contains('\x1b'),
        "{prev}"
    );

    git_in(p, &["config", "--unset", "color.ui"]);
    git_in(p, &["config", "--unset", "color.diff"]);
    assert_eq!(
        show_commit(p, "HEAD").unwrap(),
        app_git_out(p, &["show", "--stat", "--patch", "HEAD"])
    );
}

/// #1057: clicking a merge commit in the Source Control COMMITS graph must
/// show the full `diff --git` patches matching its diffstat (for both regular
/// 2-parent merges and octopus merges), not an empty combined diff.
#[test]
fn show_commit_includes_first_parent_patch_for_merge_commits() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);

    git_in(p, &["checkout", "-qb", "feat-a"]);
    std::fs::write(p.join("a.txt"), "from feat a\n").unwrap();
    git_in(p, &["add", "a.txt"]);
    git_in(p, &["commit", "-qm", "feat: a"]);

    git_in(p, &["checkout", "-q", "main"]);
    git_in(p, &["checkout", "-qb", "feat-b"]);
    std::fs::write(p.join("b.txt"), "from feat b\n").unwrap();
    git_in(p, &["add", "b.txt"]);
    git_in(p, &["commit", "-qm", "feat: b"]);

    git_in(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("seed.txt"), "one\ntwo\nmain line\n").unwrap();
    git_in(p, &["commit", "-qam", "main: diverge"]);

    git_in(
        p,
        &["merge", "-q", "--no-edit", "feat-a", "-m", "Merge feat-a"],
    );
    let merge2 = show_commit(p, "HEAD").unwrap();
    assert!(merge2.contains("a.txt | 1 +"), "diffstat present: {merge2}");
    assert!(
        merge2.contains("diff --git a/a.txt b/a.txt") && merge2.contains("+from feat a"),
        "2-parent merge must include full diff patch: {merge2}"
    );

    git_in(p, &["checkout", "-qb", "feat-c", "HEAD~1"]);
    std::fs::write(p.join("c.txt"), "from feat c\n").unwrap();
    git_in(p, &["add", "c.txt"]);
    git_in(p, &["commit", "-qm", "feat: c"]);

    git_in(p, &["checkout", "-q", "main"]);
    git_in(
        p,
        &[
            "merge",
            "-q",
            "--no-edit",
            "feat-b",
            "feat-c",
            "-m",
            "Octopus merge",
        ],
    );
    let octo = show_commit(p, "HEAD").unwrap();
    assert!(
        octo.contains("diff --git a/b.txt b/b.txt") && octo.contains("diff --git a/c.txt b/c.txt"),
        "octopus merge must include both branch patches: {octo}"
    );
}

/// #1444: `diff_against_branch` diffs from the merge base (keeping uncommitted
/// edits), equals the plain diff when the target has not moved, falls back to
/// the tip for unrelated histories, and errors on unknown branches.
#[test]
fn diff_against_branch_uses_merge_base_with_uncommitted_edits_and_fallbacks() {
    // Moved target branch: merge-base diff + uncommitted work + unknown branch error.
    let moved = branch_behind_a_moved_main();
    pin_diff_prefixes(moved.path());
    let out = diff_against_branch(moved.path(), "main").unwrap();
    assert!(out.contains("+++ b/feature.py"), "{out}");
    assert!(
        !out.contains("teammate.py") && !out.contains("app.py"),
        "{out}"
    );

    std::fs::write(
        moved.path().join("feature.py"),
        "def feature():\n    return 22\n",
    )
    .unwrap();
    let out = diff_against_branch(moved.path(), "main").unwrap();
    assert!(
        out.contains("+    return 22") && !out.contains("teammate.py"),
        "{out}"
    );
    assert!(diff_against_branch(moved.path(), "no-such-branch").is_err());

    // Working tree vs current branch, unmoved branch, and unrelated orphan branch.
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    std::fs::write(p.join("seed.txt"), "one\ntwo\nthree\n").unwrap();
    let wt = diff_against_branch(p, "main").expect("diff vs current branch");
    assert!(wt.contains("+three"), "{wt}");

    git_in(p, &["checkout", "-qb", "feature"]);
    git_in(p, &["commit", "-qam", "three"]);
    std::fs::write(p.join("new.txt"), "x\n").unwrap();
    git_in(p, &["add", "new.txt"]);
    let plain = app_git_out(p, &["diff", "main"]);
    assert!(plain.contains("+three"), "{plain}");
    assert_eq!(diff_against_branch(p, "main").unwrap(), plain);

    git_in(p, &["checkout", "-q", "--orphan", "other"]);
    git_in(p, &["rm", "-rfq", "."]);
    std::fs::write(p.join("other.txt"), "other\n").unwrap();
    git_in(p, &["add", "."]);
    git_in(p, &["commit", "-qm", "other root"]);
    assert_eq!(merge_base(p, "main"), None);
    let tip = app_git_out(p, &["diff", "main"]);
    assert!(tip.contains("seed.txt"), "{tip}");
    assert_eq!(diff_against_branch(p, "main").unwrap(), tip);
}

// --- History, commit graph, tree paths, renames & blame ------------------

/// End to end against a REAL repo: init, commit, branch, merge — then
/// assert `commit_graph` + the lane layout produce the diamond rails.
#[test]
fn commit_graph_of_a_real_merge_lays_out_the_diamond() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    init_empty_repo(&root);
    std::fs::write(root.join("a.txt"), "1\n").unwrap();
    git_in(&root, &["add", "."]);
    git_in(&root, &["commit", "-q", "-m", "root"]);
    git_in(&root, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(root.join("b.txt"), "2\n").unwrap();
    git_in(&root, &["add", "."]);
    git_in(&root, &["commit", "-q", "-m", "feature work"]);
    git_in(&root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("c.txt"), "3\n").unwrap();
    git_in(&root, &["add", "."]);
    git_in(&root, &["commit", "-q", "-m", "main work"]);
    git_in(
        &root,
        &["merge", "-q", "--no-ff", "-m", "merge feature", "feature"],
    );

    let commits = commit_graph(&root, 50);
    assert_eq!(commits.len(), 4, "root, two branches, one merge");
    assert_eq!(commits[0].summary, "merge feature");
    assert_eq!(commits[0].parents.len(), 2, "the merge has two parents");
    assert!(
        commits[0].refs.iter().any(|r| r.contains("main")),
        "HEAD decoration must survive parsing; got {:?}",
        commits[0].refs
    );
    let rows = layout_graph(commits);
    let rails: Vec<String> = rows
        .iter()
        .map(|r| r.cells.iter().map(|(ch, _)| *ch).collect())
        .collect();
    assert_eq!(
        rails,
        ["●╮", "│●", "●│", "●╯"],
        "a no-ff merge of one branch must draw the diamond"
    );
}

/// The scrubber's history is the CURRENT BRANCH, and index 0 is HEAD.
///
/// `commit_graph` logs `--branches --tags HEAD` because it draws the
/// repo-wide graph. Feeding a scrubber from it means that with any other
/// branch present, index 0 is whatever topological order put first —
/// demonstrated here with a sibling branch carrying a future committer
/// date, which sorts ahead of HEAD. Stepping back from the working tree
/// then lands on a commit the current branch does not contain (#371).
#[test]
fn branch_history_is_the_current_branch_with_head_first() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);

    git_in(p, &["checkout", "-q", "-b", "sibling"]);
    std::fs::write(p.join("sibling.txt"), "s").unwrap();
    git_in(p, &["add", "-A"]);
    let status = test_git_command()
        .arg("-C")
        .arg(p)
        .args(["commit", "-q", "-m", "sibling-future"])
        .env("GIT_COMMITTER_DATE", "2038-01-01T00:00:00")
        .env("GIT_AUTHOR_DATE", "2038-01-01T00:00:00")
        .status()
        .unwrap();
    assert!(status.success());
    git_in(p, &["checkout", "-q", "-"]);

    let head = git_in(p, &["rev-parse", "HEAD"]);
    let hist = branch_history(p, 50);
    assert!(!hist.is_empty(), "the branch has commits");
    assert_eq!(
        hist[0].hash, head,
        "index 0 must be HEAD, not whatever sorted first across branches"
    );
    assert!(
        hist.iter().all(|c| c.summary != "sibling-future"),
        "a sibling branch's commit leaked into the branch history: {:?}",
        hist.iter().map(|c| &c.summary).collect::<Vec<_>>()
    );
    let graph = commit_graph(p, 50);
    assert!(
        graph.iter().any(|c| c.summary == "sibling-future"),
        "control: commit_graph should see every branch"
    );
}

/// #371: a file added in HEAD is absent from HEAD~1's tree and present
/// in HEAD's — the positive control, so an absence is about the commit
/// rather than about the listing being empty. Directories are listed,
/// and a workspace in a repo subdirectory gets paths joined onto itself.
#[test]
fn tree_paths_lists_a_commits_files_and_folders_under_the_root() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    std::fs::create_dir_all(p.join("sub/deep")).unwrap();
    std::fs::write(p.join("sub/deep/new.txt"), "n").unwrap();
    git_in(p, &["add", "-A"]);
    git_in(p, &["commit", "-q", "-m", "add new"]);

    let before = tree_paths(p, "HEAD~1").expect("HEAD~1 lists");
    assert!(before.contains(&p.join("seed.txt")));
    assert!(!before.contains(&p.join("sub/deep/new.txt")));
    assert!(!before.contains(&p.join("sub")));

    let head = tree_paths(p, "HEAD").expect("HEAD lists");
    assert!(head.contains(&p.join("sub/deep/new.txt")));
    assert!(head.contains(&p.join("sub")), "folders are listed too");
    assert!(head.contains(&p.join("sub/deep")));

    let sub = p.join("sub");
    let nested = tree_paths(&sub, "HEAD").expect("subdir lists");
    assert!(nested.contains(&sub.join("deep/new.txt")));
    assert!(!nested.paths.iter().any(|q| q.ends_with("seed.txt")));
    assert!(tree_paths(p, "no-such-rev").is_none());

    let head_sha = git_in(p, &["rev-parse", "HEAD"]);
    let cacheinfo = format!("160000,{head_sha},vendored");
    git_in(p, &["update-index", "--add", "--cacheinfo", &cacheinfo]);
    git_in(p, &["commit", "-q", "-m", "add submodule"]);
    let with_sub = tree_paths(p, "HEAD").expect("HEAD lists");
    assert_eq!(with_sub.submodules, [p.join("vendored")]);
    assert!(with_sub.contains(&p.join("vendored/src/lib.rs")));
    assert!(!with_sub.contains(&p.join("vendoredx")));
}

/// `follow_names` traces paths across a rename (from root and subdirectory)
/// and `show_commit_file_diff` resolves pre-rename commits by the new name.
#[test]
fn follow_names_and_commit_diff_handle_renames() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_empty_repo(p);
    std::fs::create_dir(p.join("sub")).unwrap();
    std::fs::write(p.join("sub/old.py"), "one\ntwo\nthree\nfour\n").unwrap();
    git_in(p, &["add", "."]);
    git_in(p, &["commit", "-qm", "add"]);
    std::fs::write(p.join("sub/old.py"), "one\ntwo\nthree\nFOUR\n").unwrap();
    git_in(p, &["commit", "-qam", "edit"]);
    let edit = git_in(p, &["rev-parse", "--short", "HEAD"]);
    git_in(p, &["mv", "sub/old.py", "sub/new.py"]);
    git_in(p, &["commit", "-qm", "rename"]);

    let diff = show_commit_file_diff(p, &edit, "sub/new.py").unwrap();
    assert!(diff.contains("+FOUR"), "{diff}");

    let names: Vec<String> = follow_names(p, "sub/new.py", 10)
        .into_iter()
        .map(|(hash, path)| {
            assert_eq!(hash.len(), 40, "full hashes, as the scrubber keys them");
            path
        })
        .collect();
    assert_eq!(names, ["sub/new.py", "sub/old.py", "sub/old.py"]);

    let sub_names: Vec<String> = follow_names(&p.join("sub"), "new.py", 10)
        .into_iter()
        .map(|(_, path)| path)
        .collect();
    assert_eq!(sub_names, ["new.py", "old.py", "old.py"]);
    assert!(follow_names(p, "missing.py", 10).is_empty());
}

/// #1304: a rename merged from a side branch is listed on the merge,
/// one of the first-parent commits the scrubber walks. A full walk
/// went down the side branch and skipped the merge, so the scrubber
/// read the merge under the old name, which did not exist there.
#[test]
fn follow_names_lists_a_rename_merged_from_a_side_branch_on_the_merge() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_empty_repo(p);
    std::fs::write(p.join("old.py"), "a = 1\nb = 2\nc = 3\n").unwrap();
    git_in(p, &["add", "."]);
    git_in(p, &["commit", "-q", "-m", "add"]);
    let added = git_in(p, &["rev-parse", "HEAD"]);
    git_in(p, &["checkout", "-q", "-b", "side"]);
    git_in(p, &["mv", "old.py", "new.py"]);
    git_in(p, &["commit", "-q", "-m", "rename"]);
    git_in(p, &["checkout", "-q", "main"]);
    std::fs::write(p.join("other.txt"), "x\n").unwrap();
    git_in(p, &["add", "."]);
    git_in(p, &["commit", "-q", "-m", "other"]);
    git_in(p, &["merge", "-q", "--no-ff", "side", "-m", "merge"]);
    let merge = git_in(p, &["rev-parse", "HEAD"]);
    assert_eq!(
        follow_names(p, "new.py", 10),
        [(merge, "new.py".to_string()), (added, "old.py".to_string())]
    );
}

/// `file_history` and `blame` resolve tracked files at repo root and in
/// subfolders, and stay empty outside any repository.
#[test]
fn file_history_and_blame_resolve_in_repo_subfolders_and_outside() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    std::fs::create_dir(p.join("dir")).unwrap();
    std::fs::write(p.join("dir/x.txt"), "x\n").unwrap();
    git_in(p, &["add", "."]);
    git_in(p, &["commit", "-qm", "x"]);

    assert!(!file_history(p, "seed.txt", 10).is_empty());
    let b = blame(p, "seed.txt");
    assert_eq!(b.len(), 2, "blame reports every source line");
    let (first, _) = b.line(0).unwrap();
    assert_eq!(first.author, "a");
    assert!(!first.uncommitted);
    assert_eq!(first.hash.len(), 40);
    assert_eq!(b.line(1).unwrap().0.author, "a");

    assert_eq!(file_history(p, "dir/x.txt", 10).len(), 1);
    assert_eq!(blame(p, "dir/x.txt").len(), 1);

    let outside = TempDir::new().unwrap();
    let sub = outside.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join("plain.txt"), "one\n").unwrap();
    assert!(file_history(outside.path(), "sub/plain.txt", 10).is_empty());
    assert!(blame(outside.path(), "sub/plain.txt").is_empty());
}

/// #1227 & #1556: when a workspace opens above a nested repo (`tmp/sub/`),
/// `file_history`, `blame`, and `show_commit_file_diff` resolve from the
/// nested repo while untracked files stay empty.
#[test]
fn history_blame_and_commit_diff_find_repo_below_workspace_root() {
    let tmp = TempDir::new().unwrap();
    let sub = tmp.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    init_repo_with_commit(&sub);
    pin_diff_prefixes(&sub);
    std::fs::write(sub.join("new.txt"), "new\n").unwrap();

    assert_eq!(file_history(tmp.path(), "sub/seed.txt", 10).len(), 1);
    assert!(file_history(tmp.path(), "sub/new.txt", 10).is_empty());

    let b = blame(tmp.path(), "sub/seed.txt");
    assert_eq!(b.len(), 2);
    assert!(!b.line(0).unwrap().0.uncommitted);

    let raw = show_commit_file_diff(tmp.path(), "HEAD", "sub/seed.txt").unwrap();
    assert!(raw.contains("diff --git a/seed.txt b/seed.txt"), "{raw}");
    assert!(raw.lines().any(|l| l == "+two"), "{raw}");
}

// --- Branches, tags, remotes & share links -------------------------------

/// Branch CRUD lifecycle: `default_branch`, `create_branch`, `list_branches`,
/// `rename_branch`, `checkout_branch`, and `delete_branch`.
#[test]
fn branch_lifecycle_default_create_checkout_rename_and_delete() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);

    assert_eq!(default_branch(p).as_deref(), Ok("main"));

    create_branch(p, "feature/x").expect("create_branch");
    let branches = list_branches(p).expect("list_branches");
    let current: Vec<&BranchInfo> = branches.iter().filter(|b| b.is_current).collect();
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].display, "feature/x");
    assert!(
        branches
            .iter()
            .any(|b| b.display == "main" && !b.is_current)
    );

    rename_branch(p, "renamed").expect("rename_branch");
    assert_eq!(query(p).branch.as_deref(), Some("renamed"));

    checkout_branch(p, "main").expect("checkout_branch");
    assert_eq!(query(p).branch.as_deref(), Some("main"));

    delete_branch(p, "renamed").expect("delete_branch");
    assert!(
        !list_branches(p)
            .unwrap()
            .iter()
            .any(|b| b.display == "renamed"),
        "the deleted branch must be gone"
    );
}

/// #988: `force_delete_branch` refuses branches checked out in another
/// worktree, refuses stale tips atomically, and deletes both ref and config
/// when the confirmed tip still matches.
#[test]
fn force_delete_branch_checks_worktrees_and_tip_atomically() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);

    create_branch(p, "unmerged").unwrap();
    std::fs::write(p.join("wip.txt"), "one\n").unwrap();
    git_in(p, &["add", "wip.txt"]);
    git_in(p, &["commit", "-m", "wip one"]);
    let old_tip = local_branch_tip(p, "unmerged").unwrap();
    git_in(p, &["config", "branch.unmerged.description", "temp"]);
    checkout_branch(p, "main").unwrap();

    // Checked out in a linked worktree: must be refused.
    let wt_dir = TempDir::new().unwrap();
    let wt = wt_dir.path().join("wt");
    git_in(p, &["worktree", "add", wt.to_str().unwrap(), "unmerged"]);
    let err = force_delete_branch(p, "unmerged", &old_tip).unwrap_err();
    assert!(err.contains("worktree"), "{err}");
    assert_eq!(
        local_branch_tip(p, "unmerged").as_deref(),
        Some(old_tip.as_str())
    );

    // Advance the branch inside the worktree, then detach/remove the worktree.
    std::fs::write(wt.join("wip.txt"), "two\n").unwrap();
    git_in(&wt, &["add", "wip.txt"]);
    git_in(&wt, &["commit", "-m", "wip two"]);
    let new_tip = local_branch_tip(p, "unmerged").unwrap();
    assert_ne!(old_tip, new_tip);
    git_in(p, &["worktree", "remove", wt.to_str().unwrap()]);

    // Stale confirmed tip: rejected atomically without deleting the branch.
    let err = force_delete_branch(p, "unmerged", &old_tip).unwrap_err();
    assert!(err.contains("changed while confirming"), "{err}");
    assert_eq!(
        local_branch_tip(p, "unmerged").as_deref(),
        Some(new_tip.as_str())
    );

    // Matching tip: deletes ref and cleans up branch.<name> config.
    force_delete_branch(p, "unmerged", &new_tip).unwrap();
    assert_eq!(local_branch_tip(p, "unmerged"), None);
    assert!(
        crate::test_git::test_git(p)
            .args(["config", "--get", "branch.unmerged.description"])
            .output()
            .unwrap()
            .stdout
            .is_empty()
    );
}

/// #988: `force_delete_branch` refuses branches owned by an ongoing rebase or
/// bisect (which report `detached` in `worktree list`), does not dereference
/// a symbolic ref onto another branch, and restores the ref if another process
/// checks out the branch between pre-check and `update-ref`.
#[test]
fn force_delete_branch_guards_rebase_bisect_symref_and_checkout_race() {
    // 1. Ongoing rebase paused on conflict (`detached` in worktree list).
    {
        let tmp = TempDir::new().unwrap();
        let p = tmp.path();
        init_repo_with_commit(p);
        create_branch(p, "topic").unwrap();
        std::fs::write(p.join("a.txt"), "topic\n").unwrap();
        git_in(p, &["add", "a.txt"]);
        git_in(p, &["commit", "-m", "topic change"]);
        let topic_tip = local_branch_tip(p, "topic").unwrap();

        checkout_branch(p, "main").unwrap();
        std::fs::write(p.join("a.txt"), "main\n").unwrap();
        git_in(p, &["add", "a.txt"]);
        git_in(p, &["commit", "-m", "main change"]);

        checkout_branch(p, "topic").unwrap();
        let _ = crate::test_git::test_git(p)
            .args(["rebase", "main"])
            .output()
            .unwrap();
        let err = force_delete_branch(p, "topic", &topic_tip).unwrap_err();
        assert!(err.contains("worktree"), "{err}");
        assert_eq!(
            local_branch_tip(p, "topic").as_deref(),
            Some(topic_tip.as_str())
        );
    }

    // 2. Ongoing bisect (`detached` in worktree list, `BISECT_START` names branch).
    {
        let tmp = TempDir::new().unwrap();
        let p = tmp.path();
        init_repo_with_commit(p);
        create_branch(p, "topic").unwrap();
        std::fs::write(p.join("b.txt"), "1\n").unwrap();
        git_in(p, &["add", "b.txt"]);
        git_in(p, &["commit", "-m", "one"]);
        std::fs::write(p.join("b.txt"), "2\n").unwrap();
        git_in(p, &["add", "b.txt"]);
        git_in(p, &["commit", "-m", "two"]);
        let topic_tip = local_branch_tip(p, "topic").unwrap();
        git_in(p, &["bisect", "start", "HEAD", "HEAD~2"]);
        let err = force_delete_branch(p, "topic", &topic_tip).unwrap_err();
        assert!(err.contains("worktree"), "{err}");
        assert_eq!(
            local_branch_tip(p, "topic").as_deref(),
            Some(topic_tip.as_str())
        );
    }

    // 3. Symbolic ref replacement must never delete the target branch.
    {
        let tmp = TempDir::new().unwrap();
        let p = tmp.path();
        init_repo_with_commit(p);
        git_in(p, &["branch", "topic"]);
        git_in(p, &["branch", "victim"]);
        let tip = local_branch_tip(p, "topic").unwrap();
        git_in(
            p,
            &["symbolic-ref", "refs/heads/topic", "refs/heads/victim"],
        );
        let _ = force_delete_branch(p, "topic", &tip);
        assert_eq!(
            local_branch_tip(p, "victim").as_deref(),
            Some(tip.as_str()),
            "victim branch must survive --no-deref deletion"
        );
    }

    // 4. Concurrent checkout between pre-check and update-ref restores the branch.
    {
        let tmp = TempDir::new().unwrap();
        let p = tmp.path();
        init_repo_with_commit(p);
        git_in(p, &["branch", "topic"]);
        let tip = local_branch_tip(p, "topic").unwrap();
        let err = super::branches::force_delete_branch_with(p, "topic", &tip, || {
            git_in(p, &["checkout", "topic"]);
        })
        .unwrap_err();
        assert!(err.contains("worktree"), "{err}");
        assert_eq!(
            local_branch_tip(p, "topic").as_deref(),
            Some(tip.as_str()),
            "checked-out branch must be restored when checkout raced with deletion"
        );
        let head = crate::test_git::test_git(p)
            .args(["rev-parse", "--verify", "HEAD"])
            .output()
            .unwrap();
        assert!(head.status.success(), "HEAD must remain valid");
        assert_eq!(String::from_utf8_lossy(&head.stdout).trim(), tip);
    }
}

/// #1582: local tags create annotated (with message) or lightweight (empty or
/// missing message), list, and delete cleanly.
#[test]
fn local_tags_create_annotated_lightweight_list_and_delete() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);

    create_tag(p, "v1", Some("Release 1")).unwrap();
    assert_eq!(git_in(p, &["cat-file", "-t", "v1"]), "tag");
    assert_eq!(
        git_in(p, &["tag", "-l", "--format=%(contents:subject)", "v1"]),
        "Release 1"
    );

    create_tag(p, "v0", None).unwrap();
    create_tag(p, "v0b", Some("   ")).unwrap();
    assert_eq!(git_in(p, &["cat-file", "-t", "v0"]), "commit");
    assert_eq!(git_in(p, &["cat-file", "-t", "v0b"]), "commit");
    assert!(list_tags(p).unwrap().contains(&String::from("v1")));

    delete_tag(p, "v1").unwrap();
    assert!(!list_tags(p).unwrap().contains(&String::from("v1")));
}

/// #1582: `tag_remote` never guesses among ambiguous remotes (`pushDefault`
/// wins), `parse_remote_tags` drops peeled/non-tag lines, and pushing,
/// listing, and deleting tags on a bare remote leaves local tags intact.
#[test]
fn remote_tags_resolve_remote_push_list_and_delete() {
    assert_eq!(
        parse_remote_tags("abc\trefs/tags/v1\ndef\trefs/heads/main\nfff\trefs/tags/v2^{}\nnoise"),
        ["v1"]
    );

    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);

    assert_eq!(
        tag_remote(p),
        Err(String::from("no remote to push tags to"))
    );
    git_in(p, &["remote", "add", "a", "/nowhere/a"]);
    git_in(p, &["remote", "add", "b", "/nowhere/b"]);
    assert!(tag_remote(p).unwrap_err().contains("remote.pushDefault"));
    git_in(p, &["config", "remote.pushDefault", "b"]);
    assert_eq!(tag_remote(p).as_deref(), Ok("b"));

    git_in(p, &["config", "--unset", "remote.pushDefault"]);
    git_in(p, &["remote", "remove", "a"]);
    git_in(p, &["remote", "remove", "b"]);

    let remote = TempDir::new().unwrap();
    git_in(remote.path(), &["init", "-q", "--bare"]);
    git_in(
        p,
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    git_in(p, &["tag", "v1"]);
    git_in(p, &["tag", "-a", "v2", "-m", "two"]);

    assert_eq!(tag_remote(p).as_deref(), Ok("origin"));
    assert!(list_remote_tags(p, "origin").unwrap().is_empty());
    push_tags(p, "origin").unwrap();
    assert_eq!(list_remote_tags(p, "origin").unwrap(), ["v1", "v2"]);
    delete_remote_tag(p, "origin", "v1").unwrap();
    assert_eq!(list_remote_tags(p, "origin").unwrap(), ["v2"]);
    assert_eq!(git_in(p, &["tag"]), "v1\nv2", "local tags stay");
}

/// `clone_dir_name` strips `.git` and paths, remote add/list/remove
/// round-trips, and `pull_current_branch` succeeds on an up-to-date clone.
#[test]
fn remotes_crud_clone_dir_name_and_up_to_date_pull() {
    for (url, expected) in [
        ("https://codeberg.org/vitali87/croft.git", Some("croft")),
        ("git@github.com:owner/repo.git", Some("repo")),
        ("https://host/path/thing/", Some("thing")),
        ("   ", None),
    ] {
        assert_eq!(clone_dir_name(url).as_deref(), expected, "{url:?}");
    }

    let upstream = TempDir::new().unwrap();
    let up = upstream.path();
    init_repo_with_commit(up);
    add_remote(up, "upstream", "https://example.com/x.git").expect("add_remote");
    assert!(
        list_remotes(up)
            .unwrap()
            .iter()
            .any(|r| r.name == "upstream" && r.url == "https://example.com/x.git")
    );
    remove_remote(up, "upstream").expect("remove_remote");
    assert!(
        !list_remotes(up)
            .unwrap()
            .iter()
            .any(|r| r.name == "upstream")
    );

    let clone = TempDir::new().unwrap();
    let clone_path = clone.path().join("work");
    let ok = test_git_command()
        .args(["clone", "-q"])
        .arg(up)
        .arg(&clone_path)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    assert!(ok, "clone of the local upstream must succeed");
    let summary = pull_current_branch(&clone_path).expect("pull must succeed");
    assert!(
        summary.to_lowercase().contains("up to date") || summary.is_empty(),
        "an up-to-date pull reports no new work (got: {summary:?})"
    );
}

/// #1610: the permalink names HEAD's commit and the selected lines, the
/// same from an ssh or an https origin; the head link names the branch.
#[test]
fn share_links_name_the_commit_or_branch_and_the_lines() {
    let (tmp, file, sha) = share_repo("git@github.com:acme/widgets.git", true);
    for url in [
        "git@github.com:acme/widgets.git",
        "https://github.com/acme/widgets",
    ] {
        git_in(tmp.path(), &["remote", "set-url", "origin", url]);
        assert_eq!(
            share_link(&file, Some((2, 4)), LinkRev::Commit).unwrap(),
            format!("https://github.com/acme/widgets/blob/{sha}/src/main.rs#L2-L4")
        );
        assert_eq!(
            share_link(&file, Some((2, 2)), LinkRev::Branch).unwrap(),
            "https://github.com/acme/widgets/blob/main/src/main.rs#L2"
        );
    }
    git_in(
        tmp.path(),
        &[
            "remote",
            "set-url",
            "origin",
            "git@gitlab.com:acme/widgets.git",
        ],
    );
    assert_eq!(
        share_link(&file, Some((1, 3)), LinkRev::Commit).unwrap(),
        format!("https://gitlab.com/acme/widgets/-/blob/{sha}/src/main.rs#L1-3")
    );
}

/// #1610 negatives: an unpushed commit or branch, an uncommitted file,
/// an unknown host and a repository with no remote each say why instead
/// of giving a link that would not open.
#[test]
fn share_links_refuse_what_the_remote_cannot_show() {
    let (tmp, file, sha) = share_repo("git@github.com:acme/widgets.git", false);
    let err = share_link(&file, None, LinkRev::Commit).unwrap_err();
    assert!(
        err.contains(&sha[..7]) && err.contains("push it first"),
        "{err}"
    );
    let err = share_link(&file, None, LinkRev::Branch).unwrap_err();
    assert!(err.contains("branch main is not on origin"), "{err}");

    std::fs::write(tmp.path().join("src/new.rs"), "x\n").unwrap();
    git_in(
        tmp.path(),
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    let err = share_link(&tmp.path().join("src/new.rs"), None, LinkRev::Commit).unwrap_err();
    assert!(err.contains("src/new.rs is not committed"), "{err}");

    git_in(tmp.path(), &["add", "src/new.rs"]);
    let err = share_link(&tmp.path().join("src/new.rs"), None, LinkRev::Commit).unwrap_err();
    assert!(err.contains("src/new.rs is not committed"), "{err}");

    git_in(tmp.path(), &["commit", "-q", "-m", "local"]);
    let err = share_link(&file, None, LinkRev::Branch).unwrap_err();
    assert!(err.contains("branch main on origin is behind"), "{err}");

    git_in(
        tmp.path(),
        &[
            "remote",
            "set-url",
            "origin",
            "git@git.example.com:acme/widgets.git",
        ],
    );
    git_in(
        tmp.path(),
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    let err = share_link(&file, None, LinkRev::Commit).unwrap_err();
    assert!(
        err.contains("not a GitHub, GitLab or Bitbucket remote"),
        "{err}"
    );

    let bare = TempDir::new().unwrap();
    init_repo_with_commit(bare.path());
    assert_eq!(
        share_link(&bare.path().join("seed.txt"), None, LinkRev::Commit).unwrap_err(),
        "the repository has no remote to link to"
    );

    let outside = TempDir::new().unwrap();
    std::fs::write(outside.path().join("a.txt"), "x").unwrap();
    assert!(share_link(&outside.path().join("a.txt"), None, LinkRev::Commit).is_err());
}

// --- Stashes -------------------------------------------------------------

/// #1581: stash push, pop, list, `show_stash` (including untracked files
/// without mutating tree or stack), apply, and drop round-trip cleanly.
#[test]
fn stash_push_list_apply_drop_pop_and_show_round_trip() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);

    // Push + pop round-trip.
    std::fs::write(p.join("seed.txt"), "one\ntwo\nstashed\n").unwrap();
    stash_push(p, None).expect("stash push");
    assert_eq!(
        std::fs::read_to_string(p.join("seed.txt")).unwrap(),
        "one\ntwo\n"
    );
    stash_pop(p).expect("stash pop");
    assert_eq!(
        std::fs::read_to_string(p.join("seed.txt")).unwrap(),
        "one\ntwo\nstashed\n"
    );

    // Two stashes: tracked-only older stash, tracked+untracked newer stash.
    std::fs::write(p.join("seed.txt"), "one\ntwo\nfirst\n").unwrap();
    stash_push(p, None).expect("first stash");
    std::fs::write(p.join("seed.txt"), "one\ntwo\nretries = 5\n").unwrap();
    std::fs::write(p.join("extra.txt"), "brand new\n").unwrap();
    stash_push_untracked(p, Some("retries")).expect("second stash");

    let stashes = list_stashes(p).unwrap();
    assert_eq!(stashes.len(), 2);
    assert_eq!(stashes[0].index, 0, "newest stash is stash@{{0}}");

    // `show_stash` includes untracked files without applying or dropping.
    let patch = show_stash(p, 0).expect("show_stash");
    assert!(patch.contains("+retries = 5"), "{patch}");
    assert!(patch.contains("+brand new"), "untracked: {patch}");
    assert!(patch.contains("2 files changed"), "stat: {patch}");
    assert_eq!(
        std::fs::read_to_string(p.join("seed.txt")).unwrap(),
        "one\ntwo\n"
    );
    assert_eq!(list_stashes(p).unwrap().len(), 2);
    assert!(show_stash(p, 3).is_err(), "no such stash");

    // Apply older stash without dropping, then drop newest.
    stash_apply(p, 1).expect("stash_apply");
    assert_eq!(
        std::fs::read_to_string(p.join("seed.txt")).unwrap(),
        "one\ntwo\nfirst\n"
    );
    assert_eq!(list_stashes(p).unwrap().len(), 2);
    stash_drop(p, 0).expect("stash_drop");
    assert_eq!(list_stashes(p).unwrap().len(), 1);
}

/// #1581: stash messages (blank -> WIP, named tracked/untracked/staged),
/// per-stash merged tracked+untracked file lists, ages, and label truncation.
#[test]
fn stash_messages_file_lists_and_label_formatting() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);

    // 4: blank message keeps git's WIP name.
    std::fs::write(p.join("seed.txt"), "one\ntwo\nblank\n").unwrap();
    stash_push(p, Some("   ")).expect("blank-named stash");
    // 3: named tracked stash.
    std::fs::write(p.join("seed.txt"), "one\ntwo\ntracked\n").unwrap();
    stash_push(p, Some("retry tweak")).expect("named stash");
    // 2: mixed tracked + untracked files merged into one sorted list.
    std::fs::write(p.join("seed.txt"), "one\ntwo\nmixed\n").unwrap();
    std::fs::write(p.join("a_new.txt"), "untracked\n").unwrap();
    stash_push_untracked(p, Some("mixed")).expect("mixed stash");
    // 1: untracked-only stash.
    std::fs::write(p.join("z_new.txt"), "only untracked\n").unwrap();
    stash_push_untracked(p, Some("with the new file")).expect("untracked-only stash");
    // 0: staged-only stash.
    std::fs::write(p.join("seed.txt"), "one\ntwo\nstaged\n").unwrap();
    git_in(p, &["add", "seed.txt"]);
    stash_push_staged(p, Some("only staged")).expect("staged stash");

    let stashes = list_stashes(p).unwrap();
    assert_eq!(stashes.len(), 5);
    assert_eq!(
        stashes.iter().map(|s| s.index).collect::<Vec<_>>(),
        [0, 1, 2, 3, 4]
    );
    assert_eq!(
        stashes[..4]
            .iter()
            .map(|s| s.message.as_str())
            .collect::<Vec<_>>(),
        [
            "On main: only staged",
            "On main: with the new file",
            "On main: mixed",
            "On main: retry tweak",
        ]
    );
    assert!(
        stashes[4].message.starts_with("WIP on main: "),
        "{:?}",
        stashes[4]
    );
    assert_eq!(stashes[0].files, ["seed.txt"]);
    assert_eq!(stashes[1].files, ["z_new.txt"]);
    assert_eq!(stashes[2].files, ["a_new.txt", "seed.txt"]);
    assert_eq!(stashes[3].files, ["seed.txt"]);
    assert!(!stashes[3].age.is_empty(), "{:?}", stashes[3]);
    let label = stashes[3].label();
    assert!(
        label.starts_with("stash@{3}: On main: retry tweak \u{b7} ")
            && label.ends_with(" \u{b7} seed.txt"),
        "{label}"
    );

    let big = StashInfo {
        index: 4,
        message: "On main: big".into(),
        age: String::new(),
        files: ["a", "b", "c", "d", "e"].map(String::from).to_vec(),
    };
    assert_eq!(big.label(), "stash@{4}: On main: big \u{b7} a, b, c +2");
}

// --- Worktrees & PR review checkouts -------------------------------------

/// #365: review mode's checkout fetches `refs/pull/N/head` into a
/// detached sibling worktree, matches remotes by repository slug, moves the
/// checkout on a re-run after a new push, refuses a directory that is not its
/// worktree, and says why leaving must keep a checkout with edits or commits.
#[test]
fn a_pull_request_head_checks_out_into_a_sibling_worktree() {
    let tmp = TempDir::new().unwrap();
    let up = tmp.path().join("up");
    std::fs::create_dir(&up).unwrap();
    init_repo_with_commit(&up);
    let pr_commit = |msg: &str| {
        std::fs::write(up.join("pr.txt"), msg).unwrap();
        git_in(&up, &["add", "."]);
        git_in(&up, &["commit", "-q", "-m", msg]);
        let sha = git_in(&up, &["rev-parse", "HEAD"]);
        git_in(&up, &["update-ref", "refs/pull/7/head", &sha]);
        sha
    };
    let first = pr_commit("one");
    let app = tmp.path().join("app");
    git_in(tmp.path(), &["clone", "-q", up.to_str().unwrap(), "app"]);
    git_in(&app, &["config", "user.email", "a@b"]);
    git_in(&app, &["config", "user.name", "a"]);

    let path = pr_worktree_path(&app, 7).unwrap();
    assert_eq!(path, tmp.path().join("app-pr-7"));
    assert_eq!(
        remote_for_slug(&app, "o/r"),
        "https://github.com/o/r.git",
        "no remote names o/r"
    );
    git_in(
        &app,
        &["remote", "add", "fork", "git@github.com:me/fork.git"],
    );
    git_in(
        &app,
        &["remote", "add", "upstream", "https://github.com/Owner/Repo"],
    );
    assert_eq!(remote_for_slug(&app, "owner/repo"), "upstream");
    assert_eq!(remote_for_slug(&app, "me/fork"), "fork");

    assert_eq!(
        checkout_pr_worktree(&app, "origin", 7, &path, None),
        Ok(PrWorktree {
            oid: first.clone(),
            created: true
        })
    );
    assert_eq!(std::fs::read_to_string(path.join("pr.txt")).unwrap(), "one");
    assert_eq!(pr_worktree_keep_reason(&path, &first), None);

    // A new push moves the checkout review mode made, and only that.
    let second = pr_commit("two");
    let err = checkout_pr_worktree(&app, "origin", 7, &path, None).unwrap_err();
    assert!(err.contains("did not check out"), "{err}");
    assert_eq!(
        checkout_pr_worktree(&app, "origin", 7, &path, Some(&first)),
        Ok(PrWorktree {
            oid: second.clone(),
            created: false
        })
    );
    assert_eq!(std::fs::read_to_string(path.join("pr.txt")).unwrap(), "two");

    // Edits and new commits are reasons to keep it, and block refresh.
    std::fs::write(path.join("pr.txt"), "edited").unwrap();
    assert!(pr_worktree_keep_reason(&path, &second).is_some());
    git_in(&path, &["commit", "-q", "-am", "mine"]);
    let why = pr_worktree_keep_reason(&path, &second).expect("a new commit keeps it");
    assert!(why.contains("commits"), "{why}");
    let mine = git_in(&path, &["rev-parse", "HEAD"]);
    let third = pr_commit("three");
    let err = checkout_pr_worktree(&app, "origin", 7, &path, Some(&second)).unwrap_err();
    assert!(err.contains("did not check out"), "{err}");
    assert_eq!(worktree_head(&path).as_deref(), Some(mine.as_str()));
    assert_ne!(mine, third);

    // Something else at the path is never touched.
    let stray = pr_worktree_path(&app, 8).unwrap();
    std::fs::create_dir(&stray).unwrap();
    let second_pr = git_in(&up, &["rev-parse", "HEAD"]);
    git_in(&up, &["update-ref", "refs/pull/8/head", &second_pr]);
    let err = checkout_pr_worktree(&app, "origin", 8, &stray, None).unwrap_err();
    assert!(err.contains("not a worktree"), "{err}");
}

/// A lane with uncommitted work refuses to be removed, and says so.
///
/// This is the safety rule the issue names, and it is the one place
/// where being wrong destroys work rather than merely annoying someone:
/// `git worktree remove` on a dirty tree discards it.
#[test]
fn a_dirty_lane_refuses_removal_and_a_clean_one_allows_it() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    let side = TempDir::new().unwrap();
    let lane = side.path().join("lane-clean");

    git_in(
        p,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "lane",
            lane.to_str().unwrap(),
        ],
    );
    assert!(lane.is_dir(), "staging: the worktree exists");
    assert_eq!(lane_removal_block(&lane), None, "a clean lane may go");

    std::fs::write(lane.join("scratch.txt"), "unsaved").unwrap();
    let why = lane_removal_block(&lane).expect("a dirty lane must be refused");
    assert!(why.contains("uncommitted"), "{why}");

    // Ignored files refuse too even when plain `--porcelain` sees nothing.
    std::fs::remove_file(lane.join("scratch.txt")).unwrap();
    std::fs::write(lane.join(".gitignore"), "*.local\n").unwrap();
    git_in(&lane, &["add", "-A"]);
    git_in(&lane, &["commit", "-q", "-m", "ignore"]);
    std::fs::write(lane.join("secrets.local"), "TOKEN=1").unwrap();
    assert!(
        plain_status_is_clean(&lane),
        "control: plain --porcelain sees nothing"
    );
    let why = lane_removal_block(&lane).expect("ignored files must refuse");
    assert!(why.contains("ignored"), "{why}");
    std::fs::remove_file(lane.join("secrets.local")).unwrap();

    assert_eq!(
        lane_removal_block(&lane),
        None,
        "a clean committed lane is removable again"
    );
    git_in(
        p,
        &["worktree", "remove", "--force", lane.to_str().unwrap()],
    );

    // Unreadable or non-worktree paths fail closed.
    let outside = TempDir::new().unwrap();
    let why = lane_removal_block(outside.path())
        .expect("a directory that is not a worktree must be refused");
    assert!(
        why.contains("worktree") || why.contains("could not run"),
        "{why}"
    );
    assert!(
        lane_removal_block(&outside.path().join("no-such-lane")).is_some(),
        "a missing path must be refused"
    );
}

/// #348: worktree lane lifecycle records the forked base branch only on
/// success, refuses duplicates without writing a base, respects worktree
/// locks, and removes cleanly once unlocked.
#[test]
fn worktree_lane_create_base_tracking_lock_and_remove() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    init_repo_with_commit(p);
    run_git_mut(p, &["checkout", "-b", "release-42"]).expect("branch");

    let mut lane = WorktreeLane::plan(p, "parser work").expect("planned");
    assert_eq!(lane.base, None, "plan is pure and reads no git");
    assert!(lane.path.starts_with(p.parent().unwrap()), "a sibling");

    add_worktree_lane(p, &mut lane).expect("git worktree add should succeed");
    assert!(lane.path.is_dir(), "the lane directory exists");
    assert_eq!(
        lane.base.as_deref(),
        Some("release-42"),
        "records the branch HEAD was on, not a default"
    );
    assert_ne!(lane.base.as_deref(), Some(lane.branch.as_str()));
    assert_eq!(
        git_in(&lane.path, &["rev-parse", "--abbrev-ref", "HEAD"]),
        lane.branch
    );

    // Duplicate lane fails and leaves the failed attempt's base unset.
    let mut dup = WorktreeLane::plan(p, "parser work").expect("planned");
    assert!(add_worktree_lane(p, &mut dup).is_err());
    assert_eq!(dup.base, None);

    // A locked clean worktree has no uncommitted block, yet git refuses removal.
    git_in(p, &["worktree", "lock", lane.path.to_str().unwrap()]);
    assert_eq!(lane_removal_block(&lane.path), None);
    assert!(remove_worktree_lane(&lane.path).is_err());
    assert!(lane.path.is_dir());
    git_in(p, &["worktree", "unlock", lane.path.to_str().unwrap()]);

    remove_worktree_lane(&lane.path).expect("a clean unlocked lane removes");
    assert!(!lane.path.exists());
}

// --- Git state watch (#2577) ---------------------------------------------

/// #2577: external commits, staging, tags, branches, upstream pushes, and
/// checkouts each move `GitStateWatch`.
#[test]
fn outside_mutations_move_the_git_state() {
    let tmp = repo_with_two_commits();
    let p = tmp.path();
    let mut watch = settled_watch(p);

    git_in(p, &["commit", "-q", "--allow-empty", "-m", "made outside"]);
    assert!(watch.moved(&query(p)), "the commit is seen");
    assert!(!watch.moved(&query(p)), "and only once");

    std::fs::write(p.join("seed.txt"), "changed\n").unwrap();
    git_in(p, &["add", "seed.txt"]);
    assert!(watch.moved(&query(p)), "staging is seen");

    git_in(p, &["tag", "v1"]);
    assert!(watch.moved(&query(p)), "a new tag is seen");
    git_in(p, &["branch", "side"]);
    assert!(watch.moved(&query(p)), "a new branch is seen");

    // Upstream movement updates ahead count and trips the watch.
    git_in(
        p,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/repo.git",
        ],
    );
    git_in(p, &["update-ref", "refs/remotes/origin/main", "HEAD~1"]);
    git_in(p, &["config", "branch.main.remote", "origin"]);
    git_in(p, &["config", "branch.main.merge", "refs/heads/main"]);
    let status = query(p);
    assert_eq!(status.upstream.as_deref(), Some("refs/remotes/origin/main"));
    assert_eq!(status.ahead, 1);
    let mut watch = settled_watch(p);
    git_in(p, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    assert!(watch.moved(&query(p)), "the push is seen");
    assert_eq!(query(p).ahead, 0);

    git_in(p, &["checkout", "-q", "-b", "other"]);
    assert!(watch.moved(&query(p)), "a checkout is seen");
}

/// #2577 and #898: croft's own status reads write nothing git's state is
/// stamped from, even when the index's stat data is out of date and a
/// plain `git status` would rewrite it, so a refresh cannot set off the
/// next one.
#[test]
fn croft_s_own_status_reads_leave_the_git_state_still() {
    let tmp = repo_with_two_commits();
    let p = tmp.path();
    let mut watch = settled_watch(p);
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(p.join("seed.txt"), "one\ntwo\n").unwrap();
    for _ in 0..3 {
        let status = query(p);
        let _ = query_changes(p);
        assert!(!watch.moved(&status), "a status read moved git's state");
    }
}

/// #2577: in a linked worktree, `.git` is a file naming the worktree's own
/// git dir, whose `commondir` names the shared one; a commit there is seen.
#[test]
fn a_commit_in_a_linked_worktree_moves_its_git_state() {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path().join("main");
    std::fs::create_dir(&p).unwrap();
    init_repo_with_commit(&p);
    let wt = tmp.path().join("wt");
    git_in(
        &p,
        &["worktree", "add", "-q", "-b", "other", wt.to_str().unwrap()],
    );
    let dirs = git_dirs(&wt).expect("the worktree's git dirs");
    let canon = |d: &Path| d.canonicalize().unwrap();
    assert_eq!(canon(&dirs.git_dir), canon(&p.join(".git/worktrees/wt")));
    assert_eq!(canon(&dirs.common_dir), canon(&p.join(".git")));
    let mut watch = settled_watch(&wt);
    git_in(
        &wt,
        &["commit", "-q", "--allow-empty", "-m", "made outside"],
    );
    assert!(watch.moved(&query(&wt)), "the worktree's commit is seen");
}

/// #1090 fixture: `f.txt` is `head` at HEAD, `index` in the index and
/// `work` on disk.
fn repo_with_three_versions(head: &str, index: &str, work: &str) -> TempDir {
    let tmp = TempDir::new().unwrap();
    let p = tmp.path();
    let git = |args: &[&str]| {
        let out = test_git_command()
            .arg("-C")
            .arg(p)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "a@b"]);
    git(&["config", "user.name", "a"]);
    std::fs::write(p.join("f.txt"), head).unwrap();
    git(&["add", "f.txt"]);
    git(&["commit", "-qm", "init"]);
    std::fs::write(p.join("f.txt"), index).unwrap();
    git(&["add", "f.txt"]);
    std::fs::write(p.join("f.txt"), work).unwrap();
    tmp
}

/// `f.txt`'s HEAD-to-working-tree diff rows in `root`, as the Source
/// Control diff draws them, with the two texts they were built from.
fn head_to_work_rows(root: &Path) -> (FileLines, FileLines, Vec<crate::diff::DiffRow>) {
    let head = read_file_at_head(root, "f.txt").unwrap();
    let work = std::fs::read_to_string(root.join("f.txt")).unwrap();
    let head_lines: Vec<String> = head.lines().map(str::to_string).collect();
    let work_lines: Vec<String> = work.lines().map(str::to_string).collect();
    let diff = crate::diff::build_rows_with_line_endings(
        &head_lines,
        &work_lines,
        Some(&head),
        Some(&work),
    );
    (FileLines::parse(&head), FileLines::parse(&work), diff.rows)
}

/// Stage or unstage rows `picked` of `f.txt`'s diff (`whole`: the hunks
/// they touch; else just those rows), returning the outcome and the
/// index's text after it.
fn act_on_rows(
    root: &Path,
    picked: (usize, usize),
    whole: bool,
    action: HunkAction,
) -> (Result<IndexEdit, String>, String) {
    let (head, work, rows) = head_to_work_rows(root);
    let req = HunkRequest {
        rel: "f.txt",
        head: &head,
        work: &work,
        rows: &rows,
        picked,
        whole_hunks: whole,
        action,
    };
    let out = apply_hunk_to_index(root, &req);
    (out, sh_git(root, &["show", ":f.txt"]))
}

#[test]
fn stage_hunk_checks_index_identity_again_when_applying_a_gutter_deletion() {
    let disk = "A\nC\nD\n";
    let head = "A\nB\nC\nD\n";
    let staged = "A\nB\nC\nD\nextra\n";
    let tmp = repo_with_three_versions(head, staged, disk);
    let root = tmp.path();
    let (old, work, rows) = head_to_work_rows(root);
    let req = HunkRequest {
        rel: "f.txt",
        head: &old,
        work: &work,
        rows: &rows,
        picked: (1, 1),
        whole_hunks: true,
        action: HunkAction::Stage,
    };
    assert_eq!(
        apply_hunk_at_snapshot(root, &req, Some(index_fingerprint(head.as_bytes()))),
        Err(REFUSE_INDEX.into())
    );
    assert_eq!(sh_git(root, &["show", ":f.txt"]), staged);
}

/// #1090: the issue's repro. With only GAMMA staged, S on the hunk stages
/// the rest and U on it unstages everything, instead of "patch does not
/// apply".
#[test]
fn hunk_actions_work_on_a_partly_staged_hunk() {
    let head = "alpha\nbeta\ngamma\ndelta\nepsilon\n";
    let work = "alpha\nBETA\nGAMMA\nDELTA\nepsilon\n";
    let tmp = repo_with_three_versions(head, "alpha\nbeta\nGAMMA\ndelta\nepsilon\n", work);
    let (out, index) = act_on_rows(tmp.path(), (2, 2), true, HunkAction::Stage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, work);
    let (out, index) = act_on_rows(tmp.path(), (2, 2), true, HunkAction::Unstage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, head);
    let (out, index) = act_on_rows(tmp.path(), (2, 2), true, HunkAction::Unstage);
    assert_eq!(out, Ok(IndexEdit::Unchanged), "nothing staged is left");
    assert_eq!(index, head);
}

/// #1090 review: with a repeated deleted line, staging the SECOND one
/// deletes that one, not the first that has the same text.
#[test]
fn staging_a_repeated_deleted_line_removes_the_one_selected() {
    let head = "a\nx\ny\nx\nz\n";
    let tmp = repo_with_three_versions(head, head, "a\nz\n");
    let (_, _, rows) = head_to_work_rows(tmp.path());
    assert_eq!(rows[3], crate::diff::DiffRow::Removed { left: 3 });
    let (out, index) = act_on_rows(tmp.path(), (3, 3), false, HunkAction::Stage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, "a\nx\ny\nz\n");
}

/// #1090 review: the same for Unstage of a repeated staged insertion.
#[test]
fn unstaging_a_repeated_added_line_removes_the_one_selected() {
    let work = "a\ndup\nmid\ndup\nz\n";
    let tmp = repo_with_three_versions("a\nz\n", work, work);
    let (_, _, rows) = head_to_work_rows(tmp.path());
    assert_eq!(rows[3], crate::diff::DiffRow::Added { right: 3 });
    let (out, index) = act_on_rows(tmp.path(), (3, 3), false, HunkAction::Unstage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, "a\ndup\nmid\nz\n");
}

/// #1090 review: one line from the middle of a long insertion lands where
/// it was inserted, with real context around it, not at the end of the
/// file or not at all.
#[test]
fn staging_one_line_inside_a_long_insertion_puts_it_in_place() {
    let head = "a\nb\nc\nd\ne\n";
    let added: String = (1..=20).map(|i| format!("add{i}\n")).collect();
    let work = format!("a\nb\nc\n{added}d\ne\n");
    let tmp = repo_with_three_versions(head, head, &work);
    // Rows 3..=22 are the insertion; row 12 is add10.
    let (out, index) = act_on_rows(tmp.path(), (12, 12), false, HunkAction::Stage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, "a\nb\nc\nadd10\nd\ne\n");
    let (out, index) = act_on_rows(tmp.path(), (3, 3), false, HunkAction::Stage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, "a\nb\nc\nadd1\nadd10\nd\ne\n");
}

/// #1090 review: a line staged as `Y` and then deleted on disk shows as
/// the deletion of HEAD's `b`; staging that deletion empties the line from
/// the index rather than reporting it already staged, and the same holds
/// for an insertion edited again after staging.
#[test]
fn a_hunk_edited_after_staging_stages_and_unstages_whole() {
    let tmp = repo_with_three_versions("a\nb\nc\n", "a\nY\nc\n", "a\nc\n");
    let (out, index) = act_on_rows(tmp.path(), (1, 1), false, HunkAction::Stage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, "a\nc\n");
    let tmp = repo_with_three_versions("a\nc\n", "a\nX1\nc\n", "a\nX2\nc\n");
    let (out, index) = act_on_rows(tmp.path(), (1, 1), false, HunkAction::Unstage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, "a\nc\n");
}

/// #1090 negative: picking part of a hunk whose staged text is neither
/// HEAD's nor the file's is refused, and the index keeps what it had.
#[test]
fn part_of_a_hunk_edited_after_staging_is_refused() {
    let index_text = "a\nY\nc\nd\n";
    let tmp = repo_with_three_versions("a\nb\nc\nd\n", index_text, "a\nB\nC\nd\n");
    let (out, index) = act_on_rows(tmp.path(), (2, 2), false, HunkAction::Stage);
    assert_eq!(out, Err(index_hunks::REFUSE_EDITED.to_string()));
    assert_eq!(index, index_text);
}

/// #1090 review: a staged change on a line next to the hunk leaves it
/// unclear where the hunk sits in the index, so S and U refuse and the
/// index keeps the staged change, instead of dropping it or staging over
/// it.
#[test]
fn a_hunk_next_to_a_staged_change_is_refused() {
    // (HEAD, index, working tree, the hunk's row, action)
    for (head, index_text, work, row, action) in [
        (
            "top\nA\nbottom\n",
            "top\nZ\nbottom\n",
            "top\nX\nA\nbottom\n",
            1,
            HunkAction::Stage,
        ),
        ("a\nb\nc\n", "a\nb\nX\n", "a\nc\n", 1, HunkAction::Stage),
        (
            "top\nA\nbottom\n",
            "top\nX\nbottom\n",
            "top\nA\nX\nbottom\n",
            2,
            HunkAction::Unstage,
        ),
    ] {
        let tmp = repo_with_three_versions(head, index_text, work);
        let (out, index) = act_on_rows(tmp.path(), (row, row), true, action);
        assert_eq!(
            out,
            Err(index_hunks::REFUSE_NEIGHBOURS.to_string()),
            "{head:?} {index_text:?} {work:?}"
        );
        assert_eq!(index, index_text);
    }
}

/// #1090: a selection across two hunks stages the picked rows of both in
/// one patch, the second hunk placed after the first one's change in
/// length.
#[test]
fn a_selection_across_two_hunks_stages_both() {
    let head: String = (1..=12).map(|i| format!("l{i}\n")).collect();
    let work = head
        .replace("l1\n", "L1\nL1b\nL1c\n")
        .replace("l12\n", "L12\n");
    let tmp = repo_with_three_versions(&head, &head, &work);
    let (_, _, rows) = head_to_work_rows(tmp.path());
    let last = rows.len() - 1;
    let (out, index) = act_on_rows(tmp.path(), (0, last), false, HunkAction::Stage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, work);
    let (out, index) = act_on_rows(tmp.path(), (0, last), false, HunkAction::Unstage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, head);
}

/// #1232 with #1090: a file without a final newline stages and unstages
/// byte for byte, the selected added line carrying the newline the line
/// before it needs.
#[test]
fn unterminated_last_lines_stage_and_unstage_exactly() {
    let tmp = repo_with_three_versions("a", "a", "a\nb");
    let (out, index) = act_on_rows(tmp.path(), (1, 1), false, HunkAction::Stage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, "a\nb");
    let (out, index) = act_on_rows(tmp.path(), (0, 0), true, HunkAction::Unstage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, "a");
    let tmp = repo_with_three_versions("a\nb", "a\nb", "a\nb\nc\n");
    let (out, index) = act_on_rows(tmp.path(), (1, 1), true, HunkAction::Stage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, "a\nb\nc\n");
    let (out, index) = act_on_rows(tmp.path(), (1, 1), true, HunkAction::Unstage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, "a\nb");
}

/// #1236 with #1090: a hunk of an `eol=crlf` file reaches the index with
/// LF endings, as `git add` would store it.
#[test]
fn staging_a_hunk_of_a_crlf_checkout_stores_lf() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let patch = crlf_checkout_with_one_edit(root, "*.bat text eol=crlf\n", &[]);
    assert!(patch.contains("TWO"), "{patch}");
    let head = read_file_at_head(root, "run.bat").unwrap();
    let work = std::fs::read_to_string(root.join("run.bat")).unwrap();
    let head_lines: Vec<String> = head.lines().map(str::to_string).collect();
    let work_lines: Vec<String> = work.lines().map(str::to_string).collect();
    let diff = crate::diff::build_rows_with_line_endings(
        &head_lines,
        &work_lines,
        Some(&head),
        Some(&work),
    );
    let (h, w) = (FileLines::parse(&head), FileLines::parse(&work));
    let req = HunkRequest {
        rel: "run.bat",
        head: &h,
        work: &w,
        rows: &diff.rows,
        picked: crate::diff::hunk_range_at(&diff.rows, 0).unwrap(),
        whole_hunks: true,
        action: HunkAction::Stage,
    };
    assert!(matches!(
        apply_hunk_to_index(root, &req),
        Ok(IndexEdit::Patch(_))
    ));
    assert_eq!(
        sh_git(root, &["show", ":run.bat"]),
        "echo one\necho TWO\necho three\necho four\n"
    );
    let req = HunkRequest {
        action: HunkAction::Unstage,
        ..req
    };
    assert!(matches!(
        apply_hunk_to_index(root, &req),
        Ok(IndexEdit::Patch(_))
    ));
    assert_eq!(sh_git(root, &["show", ":run.bat"]), head);
}

/// The selected-lines patches as `git diff` would write them, cut against
/// an index that still equals HEAD (#214's cases, now built from the
/// index, #1090).
fn plan_on_clean_index(head: &str, work: &str, picked: (usize, usize)) -> IndexEdit {
    let (h, w) = (FileLines::parse(head), FileLines::parse(work));
    let head_lines: Vec<String> = head.lines().map(str::to_string).collect();
    let work_lines: Vec<String> = work.lines().map(str::to_string).collect();
    let diff =
        crate::diff::build_rows_with_line_endings(&head_lines, &work_lines, Some(head), Some(work));
    let req = HunkRequest {
        rel: "f.txt",
        head: &h,
        work: &w,
        rows: &diff.rows,
        picked,
        whole_hunks: false,
        action: HunkAction::Stage,
    };
    index_hunks::plan_index_edit(&req, &h, false).unwrap()
}

/// #214: rows outside the selection stay as the index has them: an
/// unselected `+` is left out, an unselected `-` stays as context.
#[test]
fn selected_lines_keep_unselected_changes_out_of_the_patch() {
    assert_eq!(
        plan_on_clean_index("a\nb\nc\nd\n", "a\nX\nY\nd\n", (1, 1)),
        IndexEdit::Patch("--- a/f.txt\n+++ b/f.txt\n@@ -1,4 +1,4 @@\n a\n-b\n+X\n c\n d\n".into()),
        "only b -> X is staged; c stays and Y does not come in"
    );
    assert_eq!(
        plan_on_clean_index("a\nb\n", "a\nx\ny\nb\n", (1, 1)),
        IndexEdit::Patch("--- a/f.txt\n+++ b/f.txt\n@@ -1,2 +1,3 @@\n a\n+x\n b\n".into()),
        "one added line of several"
    );
    assert_eq!(
        plan_on_clean_index("a\nb\nc\nd\n", "a\nd\n", (1, 1)),
        IndexEdit::Patch("--- a/f.txt\n+++ b/f.txt\n@@ -1,4 +1,3 @@\n a\n-b\n c\n d\n".into()),
        "one deletion of several"
    );
    assert_eq!(
        plan_on_clean_index("a\nb\nc\n", "a\nB\nc\n", (0, 0)),
        IndexEdit::Unchanged,
        "a selection of context only changes nothing"
    );
}

/// #214: git takes a selected-lines patch whose first change is an
/// unselected one, and stages only the selected line.
#[test]
fn a_selection_after_an_unselected_change_stages_only_it() {
    let tmp = repo_with_three_versions("a\nb\nc\n", "a\nb\nc\n", "X\nY\nc\n");
    let (out, index) = act_on_rows(tmp.path(), (1, 1), false, HunkAction::Stage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, "a\nY\nc\n");
    let tmp = repo_with_three_versions("a\nb\nc\nd\n", "a\nb\nc\nd\n", "a\nX\nY\nd\n");
    let (out, index) = act_on_rows(tmp.path(), (1, 1), false, HunkAction::Stage);
    assert!(matches!(out, Ok(IndexEdit::Patch(_))), "{out:?}");
    assert_eq!(index, "a\nX\nc\nd\n");
}

/// #1090 negative: when repeated lines let the index's text be read as
/// either version of an unpicked row, the action is refused.
#[test]
fn rows_the_index_can_be_read_two_ways_are_refused() {
    use crate::diff::DiffRow;
    let text = FileLines::parse("a\nx\nz\n");
    // A diff that removes `x` and adds it back: the index's `x` is either
    // row's.
    let rows = [
        DiffRow::Equal { left: 0, right: 0 },
        DiffRow::Removed { left: 1 },
        DiffRow::Added { right: 1 },
        DiffRow::Equal { left: 2, right: 2 },
    ];
    let req = HunkRequest {
        rel: "f.txt",
        head: &text,
        work: &text,
        rows: &rows,
        picked: (2, 2),
        whole_hunks: false,
        action: HunkAction::Stage,
    };
    assert_eq!(
        index_hunks::plan_index_edit(&req, &text, false),
        Err(index_hunks::REFUSE_AMBIGUOUS.to_string())
    );
}

#[test]
fn repeated_rows_near_the_search_limit_still_refuse_an_ambiguous_selection() {
    use crate::diff::DiffRow;
    let head = FileLines::parse("a\nz\n");
    let work = FileLines::parse(&format!("a\n{}z\n", "x\n".repeat(2000)));
    let index = FileLines::parse(&format!("a\n{}z\n", "x\n".repeat(1000)));
    let mut rows = vec![DiffRow::Equal { left: 0, right: 0 }];
    rows.extend((1..=2000).map(|right| DiffRow::Added { right }));
    rows.push(DiffRow::Equal {
        left: 1,
        right: 2001,
    });
    let req = HunkRequest {
        rel: "f.txt",
        head: &head,
        work: &work,
        rows: &rows,
        picked: (1, 1999),
        whole_hunks: false,
        action: HunkAction::Stage,
    };
    assert_eq!(
        index_hunks::plan_index_edit(&req, &index, false),
        Err(index_hunks::REFUSE_AMBIGUOUS.to_string())
    );
}

/// #1090 negative: a selection inside a hunk too large to read line by
/// line on a keypress is refused; the whole hunk still works.
#[test]
fn a_selection_in_a_huge_hunk_is_refused_but_the_hunk_is_not() {
    let added: String = (0..1500).map(|i| format!("n{i}\n")).collect();
    let head = FileLines::parse("a\nz\n");
    let work = FileLines::parse(&format!("a\n{added}z\n"));
    let mut rows = vec![crate::diff::DiffRow::Equal { left: 0, right: 0 }];
    rows.extend((1..=1500).map(|right| crate::diff::DiffRow::Added { right }));
    rows.push(crate::diff::DiffRow::Equal {
        left: 1,
        right: 1501,
    });
    let req = HunkRequest {
        rel: "f.txt",
        head: &head,
        work: &work,
        rows: &rows,
        picked: (700, 700),
        whole_hunks: false,
        action: HunkAction::Unstage,
    };
    assert_eq!(
        index_hunks::plan_index_edit(&req, &work, false),
        Err(index_hunks::REFUSE_TOO_LARGE.to_string())
    );
    let req = HunkRequest {
        whole_hunks: true,
        ..req
    };
    let Ok(IndexEdit::Patch(patch)) = index_hunks::plan_index_edit(&req, &work, false) else {
        panic!("the whole hunk unstages");
    };
    assert!(patch.starts_with("--- a/f.txt\n+++ b/f.txt\n@@ -1,1502 +1,2 @@\n a\n-n0\n"));
}

/// #1090 negative: rows that do not describe the two texts (a view drawn
/// before the file changed) are refused before anything is read off them.
#[test]
fn rows_that_do_not_match_the_texts_are_refused() {
    let head = FileLines::parse("a\nb\n");
    let work = FileLines::parse("a\nB\nc\n");
    let rows = [
        crate::diff::DiffRow::Equal { left: 0, right: 0 },
        crate::diff::DiffRow::Replaced { left: 1, right: 1 },
    ];
    let req = HunkRequest {
        rel: "f.txt",
        head: &head,
        work: &work,
        rows: &rows,
        picked: (1, 1),
        whole_hunks: true,
        action: HunkAction::Stage,
    };
    assert_eq!(
        index_hunks::plan_index_edit(&req, &head, false),
        Err(REFUSE_STALE.to_string())
    );
}

/// `FileLines` keeps each line's `\r\n` and the missing final newline,
/// but a `\r` ending an unterminated last line is text.
#[test]
fn file_lines_split_like_git_counts_lines() {
    let f = FileLines::parse("a\r\nb\nc\r");
    assert_eq!(f.lines, ["a", "b", "c\r"]);
    assert_eq!(f.crlf, [true, false, false]);
    assert!(f.no_final_nl);
    assert_eq!(FileLines::parse(""), FileLines::default());
    let f = FileLines::parse("\n");
    assert_eq!(f.lines, [""]);
    assert!(!f.no_final_nl);
}

/// #1238 with #1090: Stage and Unstage of a hunk refuse a filtered file
/// before reading its index text, and leave the index as it was.
#[test]
fn index_hunk_actions_refuse_a_filtered_file() {
    let tmp = TempDir::new().unwrap();
    filtered_repo(tmp.path());
    let before = sh_git(tmp.path(), &["show", ":data.txt"]);
    let head = FileLines::parse(&read_file_at_head(tmp.path(), "data.txt").unwrap());
    let work = FileLines::parse(&std::fs::read_to_string(tmp.path().join("data.txt")).unwrap());
    let rows = crate::diff::build_diff_rows(&head.lines, &work.lines);
    for (action, verb) in [
        (HunkAction::Stage, "stage"),
        (HunkAction::Unstage, "unstage"),
    ] {
        let req = HunkRequest {
            rel: "data.txt",
            head: &head,
            work: &work,
            rows: &rows,
            picked: (0, rows.len() - 1),
            whole_hunks: true,
            action,
        };
        assert_eq!(
            apply_hunk_to_index(tmp.path(), &req),
            Err(format!(
                "data.txt uses the rot13 filter: {verb} the whole file, not a part"
            ))
        );
    }
    assert_eq!(
        sh_git(tmp.path(), &["show", ":data.txt"]),
        before,
        "index untouched"
    );
}

#[test]
fn native_repo_discovery_and_refs_handle_subdirs_worktrees_detached_and_packed_refs() {
    let outside = TempDir::new().unwrap();
    assert_eq!(
        native::lookup_repo_dirs(outside.path()),
        native::RepoLookup::NotInRepo
    );
    assert_eq!(native::current_branch(outside.path()), Some(None));
    assert_eq!(repo_toplevel(outside.path()), None);

    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    let canon_root = root.canonicalize().unwrap();
    git_in(root, &["init", "-q", "-b", "main"]);
    git_in(root, &["config", "user.email", "t@e"]);
    git_in(root, &["config", "user.name", "t"]);
    let sub = root.join("nested/dir");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(sub.join("a.txt"), "hello\n").unwrap();
    git_in(root, &["add", "-A"]);
    git_in(root, &["commit", "-q", "-m", "init"]);
    let tip = git_in(root, &["rev-parse", "refs/heads/main"]);

    assert_eq!(repo_toplevel(&sub), Some(canon_root.clone()));
    assert_eq!(
        native::current_branch(&sub),
        Some(Some(String::from("main")))
    );
    assert_eq!(native::default_branch(&sub), Some(String::from("main")));
    assert_eq!(
        native::local_branch_tip(&sub, "main"),
        Some(Some(tip.clone()))
    );
    assert_eq!(native::local_branch_tip(&sub, "no-such-branch"), Some(None));

    // Packed refs must resolve identically to loose refs.
    git_in(root, &["pack-refs", "--all"]);
    assert_eq!(
        native::local_branch_tip(&sub, "main"),
        Some(Some(tip.clone()))
    );
    assert_eq!(native::default_branch(&sub), Some(String::from("main")));

    // Linked worktree with `.git` file (`gitdir:`) + `commondir`.
    let wt_parent = TempDir::new().unwrap();
    let wt = wt_parent.path().join("wt-feat");
    git_in(
        root,
        &["worktree", "add", "-q", "-b", "feat", wt.to_str().unwrap()],
    );
    assert_eq!(repo_toplevel(&wt), Some(wt.canonicalize().unwrap()));
    assert_eq!(
        native::current_branch(&wt),
        Some(Some(String::from("feat")))
    );
    assert_eq!(
        native::local_branch_tip(&wt, "main"),
        Some(Some(tip.clone()))
    );

    // Detached HEAD must resolve as `Some(None)` (definitive detached, no fork).
    git_in(&wt, &["checkout", "-q", "--detach", &tip]);
    assert_eq!(native::current_branch(&wt), Some(None));
    assert_eq!(current_branch(&wt), None);
}

#[test]
fn native_filter_attr_precheck_detects_gitattributes_and_info_attributes() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    git_in(root, &["init", "-q", "-b", "main"]);
    git_in(root, &["config", "user.email", "t@e"]);
    git_in(root, &["config", "user.name", "t"]);
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub/a.txt"), "plain\n").unwrap();
    git_in(root, &["add", "-A"]);
    git_in(root, &["commit", "-q", "-m", "init"]);

    // Only assert the negative fast-path when the host's global/system git
    // config does not itself declare a filter/include/attributesFile.
    let host_has_global_filter_or_include =
        native::config_may_contain(root, &[b"attributesfile", b"filter", b"include"]);
    if !host_has_global_filter_or_include {
        assert!(!native::may_have_filter_attr(root, "sub/a.txt"));
        // Adding a non-filter .gitattributes still keeps the fast path active.
        std::fs::write(root.join(".gitattributes"), "*.txt text eol=lf\n").unwrap();
        assert!(!native::may_have_filter_attr(root, "sub/a.txt"));
    }

    // Any `filter` rule in ancestor `.gitattributes` or `.git/info/attributes`
    // immediately disables the skip so `git check-attr` handles it accurately.
    std::fs::write(root.join(".gitattributes"), "*.dat filter=lfs\n").unwrap();
    assert!(native::may_have_filter_attr(root, "sub/a.txt"));
    std::fs::remove_file(root.join(".gitattributes")).unwrap();

    std::fs::create_dir_all(root.join(".git/info")).unwrap();
    std::fs::write(root.join(".git/info/attributes"), "*.bin filter=custom\n").unwrap();
    assert!(native::may_have_filter_attr(root, "sub/a.txt"));

    // Parent-traversal paths conservatively fall back.
    assert!(native::may_have_filter_attr(root, "../outside.txt"));
}

#[test]
fn cat_file_batch_serves_head_rev_subdir_and_invalidates_on_index_mutation() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path();
    git_in(root, &["init", "-q", "-b", "main"]);
    git_in(root, &["config", "user.email", "t@e"]);
    git_in(root, &["config", "user.name", "t"]);
    let sub = root.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(root.join("a.txt"), "v1\n").unwrap();
    std::fs::write(sub.join("b.txt"), "sub-v1\n").unwrap();
    git_in(root, &["add", "-A"]);
    git_in(root, &["commit", "-q", "-m", "c1"]);

    assert_eq!(read_file_at_head(root, "a.txt").as_deref(), Ok("v1\n"));
    assert_eq!(
        read_file_at_rev(&sub, "HEAD", "b.txt").as_deref(),
        Ok("sub-v1\n")
    );
    assert_eq!(
        read_bytes_at_index(root, "a.txt").unwrap(),
        Some(b"v1\n".to_vec())
    );
    assert_eq!(read_bytes_at_index(root, "untracked.txt").unwrap(), None);
    assert!(read_file_at_head(root, "does-not-exist.txt").is_err());

    // Mutate the index while the persistent `cat-file --batch` worker is warm;
    // the index stamp check must respawn the worker so staged bytes are fresh.
    std::fs::write(root.join("a.txt"), "v2-staged\n").unwrap();
    git_in(root, &["add", "a.txt"]);
    assert_eq!(
        read_bytes_at_index(root, "a.txt").unwrap(),
        Some(b"v2-staged\n".to_vec())
    );
    assert_eq!(
        read_file_at_stage(root, "a.txt", 0).as_deref(),
        Ok("v2-staged\n")
    );
    // HEAD is still v1 until commit.
    assert_eq!(read_file_at_head(root, "a.txt").as_deref(), Ok("v1\n"));

    // Committing updates HEAD immediately on the warm worker.
    git_in(root, &["commit", "-q", "-m", "c2"]);
    assert_eq!(
        read_file_at_head(root, "a.txt").as_deref(),
        Ok("v2-staged\n")
    );
    assert_eq!(
        read_file_at_rev(root, "HEAD~1", "a.txt").as_deref(),
        Ok("v1\n")
    );
}

#[test]
fn native_discovery_defers_bare_repositories_to_git() {
    let tmp = tempfile::tempdir().unwrap();
    let bare = tmp.path().join("repo.git");
    std::fs::create_dir(&bare).unwrap();
    git_in(&bare, &["init", "--bare", "-q", "-b", "main"]);

    assert_eq!(native::lookup_repo_dirs(&bare), native::RepoLookup::Unknown);
    assert_eq!(
        native::lookup_repo_dirs(&bare.join("hooks")),
        native::RepoLookup::Unknown
    );
    assert_eq!(native::current_branch(&bare), None);
    assert_eq!(current_branch(&bare).as_deref(), Some("main"));
}

#[test]
fn preview_blob_is_a_bounded_local_read_of_the_exact_head_or_index() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    init_empty_repo(root);
    let nested = root.join("art");
    std::fs::create_dir(&nested).unwrap();
    let file = nested.join("a b.png");
    std::fs::write(&file, b"old\0").unwrap();
    git_in(root, &["add", "art"]);
    git_in(root, &["commit", "-m", "art"]);
    std::fs::write(&file, b"new\0").unwrap();
    git_in(root, &["add", "art"]);
    std::fs::write(&file, b"disk").unwrap();
    let read = |version, limit| read_preview_blob(&nested, "a b.png", version, limit);
    assert_eq!(read(BlobRevision::Head, 4).unwrap().unwrap(), b"old\0");
    assert_eq!(read(BlobRevision::Index, 4).unwrap().unwrap(), b"new\0");
    assert!(read(BlobRevision::Head, 3).unwrap_err().contains("limit"));
    assert!(
        read_preview_blob(root, "missing.png", BlobRevision::Head, 100)
            .unwrap()
            .is_none()
    );
    for invalid in ["../a b.png", "/tmp/a.png", "a\nHEAD:other.png", ""] {
        assert!(read_preview_blob(&nested, invalid, BlobRevision::Head, 100).is_err());
    }
}

#[test]
fn preview_blob_skips_checkout_filters_and_never_returns_a_tree() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    init_empty_repo(root);
    std::fs::create_dir(root.join("nested")).unwrap();
    std::fs::write(root.join("nested/a.png"), "raw").unwrap();
    std::fs::write(root.join(".gitattributes"), "*.png filter=demo\n").unwrap();
    git_in(root, &["add", "."]);
    git_in(root, &["commit", "-m", "image"]);
    git_in(
        root,
        &["config", "filter.demo.smudge", "sed s/raw/filtered/"],
    );
    let bytes = read_preview_blob(root, "nested/a.png", BlobRevision::Head, 10)
        .unwrap()
        .unwrap();
    assert_eq!(bytes, b"raw");
    assert!(read_preview_blob(root, "nested", BlobRevision::Head, 1000).is_err());
}
