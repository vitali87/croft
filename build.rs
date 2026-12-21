// The welcome panel used to bake `git log` output (`CROFT_RELEASE_COMMITS`)
// and the repository remote (`CROFT_REPOSITORY_REMOTE`) into the binary at
// build time. Both are gone: the panel now renders hand-curated release
// highlights from `src/release_notes/`, baked in by `bake_release_notes`
// below (compiled-in data, zero network, never derived from a forge).
//
// What IS baked now is build provenance — the short git hash (`-dirty` when
// the tree has uncommitted changes) and the UTC build time — for `--version`
// and the splash badge. Two builds can share a crate version (0.1.758 was
// both the broken and the fixed binary in the 2026-08-22 session-host
// incident); provenance is what tells them apart. This is identification
// only, not forge-derived content. A tree without git (registry or git
// snapshots, tarballs) builds as `unknown`, which is itself a signal: such
// a build can never ship local changes (see `source_snapshot_warning` in
// `src/remote.rs`). A checkout tracked only as a subdirectory of a larger
// repo also bakes `unknown` — telling that layout apart from a snapshot
// unpacked inside an unrelated repo isn't worth the risk of baking an
// ancestor's commit, so it deliberately trades provenance away (no warning
// covers it; the snapshot warning is path-based and won't fire).
//
// Watching: cargo's default (rerun on any package-file change) misses moves
// of HEAD with no source edit — commit, branch switch, stage — which left
// the baked hash stale. So the git metadata is watched explicitly (worktree
// HEAD, index, refs, packed-refs via `--git-path`, which resolves worktree
// layouts). Emitting any rerun-if-changed disables cargo's default watch,
// so the package files that shape the binary (and flip `-dirty`) are
// re-declared alongside. Outside a git tree nothing is emitted and cargo's
// default behavior stands.
#[path = "src/lsp/build_manifests.rs"]
mod build_manifests;
#[path = "src/release_notes/select.rs"]
mod select;
#[path = "build_ts_pack.rs"]
mod ts_build;

/// Bake this build's release highlights into the binary.
///
/// `select::baked` chooses them: the pending fragments in
/// `src/release_notes/unreleased/` when any of them has a feature or a fix,
/// otherwise `src/release_notes/<version>.md`. Each pull request writes a
/// fragment of its own and the version-bump workflow folds them into the
/// next version's notes after merge, so no two open pull requests edit one
/// file or one version line.
///
/// A build with neither is a BUILD error rather than an empty panel, keeping
/// the guarantee the single file gave: a binary always describes itself.
/// `CROFT_NOTES_UNRELEASED` tells the panel which of the two it got, so a
/// build past its version's release does not claim the notes are that
/// release's.
fn bake_release_notes() {
    let root = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_default();
    let dir = std::path::Path::new(&root)
        .join("src")
        .join("release_notes");
    // Watch the directory, which cargo scans as a whole, `unreleased/`
    // included: a fragment added or removed, or the next version's file,
    // must rebuild, and editing any of them must too.
    println!("cargo:rerun-if-changed={}", dir.display());
    let baked = select::baked(&dir, &version).unwrap_or_else(|e| panic!("{e}"));
    let out =
        std::path::Path::new(&std::env::var("OUT_DIR").expect("OUT_DIR")).join("release_notes.md");
    if std::fs::read_to_string(&out).ok().as_deref() != Some(baked.text.as_str()) {
        std::fs::write(&out, baked.text).expect("write release notes");
    }
    println!(
        "cargo:rustc-env=CROFT_NOTES_UNRELEASED={}",
        u8::from(baked.unreleased)
    );
}

fn main() {
    bake_release_notes();
    let root = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR");
    build_manifests::generate_bundled_manifests(
        std::path::Path::new(&root),
        std::path::Path::new(&out_dir),
    );
    ts_build::build_grammars_and_cold_pager(
        std::path::Path::new(&root),
        std::path::Path::new(&out_dir),
    );
    // git discovery walks UP from `-C`, so a crate unpacked inside some
    // unrelated repo (`cargo publish --dry-run` verifying under
    // `target/package/`, a registry snapshot under a $HOME that is itself a
    // git repo) would happily bake that ANCESTOR's commit as provenance.
    // Only a directory that is its own repo toplevel speaks for the source.
    let Some(info) = query_git_provenance(&root) else {
        println!("cargo:rustc-env=CROFT_GIT_HASH=unknown");
        println!("cargo:rustc-env=CROFT_GIT_HASH_FULL=unknown");
        emit_build_time();
        // In this branch `.git` is absent (a dir with its own `.git` is its
        // own toplevel), so declaring it forces a rerun every build: pure git
        // operations touch no package file, and a later `git init`/adoption
        // of the tree would otherwise leave `unknown` baked until an actual
        // source edit.
        println!("cargo:rerun-if-changed={root}/.git");
        return;
    };
    let dirty = git_dirty_state(&root);
    let suffix = if dirty.as_ref().is_some_and(|d| d.is_dirty) {
        "-dirty"
    } else {
        ""
    };
    // Two spellings of the same provenance: the short label for display
    // (`--version`, splash badge) and the full commit ID for comparison —
    // abbreviation length follows `core.abbrev`/repo size, so short labels
    // for one commit can differ between builds and would read as false
    // drift (see `probe_drift` in `src/update_watch.rs`).
    println!("cargo:rustc-env=CROFT_GIT_HASH={}{suffix}", info.short);
    println!("cargo:rustc-env=CROFT_GIT_HASH_FULL={}{suffix}", info.full);
    emit_build_time();
    watch_provenance_inputs(
        &root,
        &info.git_paths,
        dirty.as_ref().map(|d| d.witness_paths.as_slice()),
    );
}

struct GitProvenance {
    short: String,
    full: String,
    git_paths: Vec<String>,
}

struct GitDirty {
    is_dirty: bool,
    witness_paths: Vec<String>,
}

/// Query toplevel, HEAD (short and full), and watched git metadata paths in a
/// single `git rev-parse` subprocess. Returns `None` unless `dir` is the
/// working-tree root of its own repository — the one case where git's answers
/// describe THIS source rather than some repository that merely contains it.
fn query_git_provenance(dir: &str) -> Option<GitProvenance> {
    let meta = git_output(
        dir,
        &[
            "rev-parse",
            "--show-toplevel",
            "--git-path",
            "HEAD",
            "--git-path",
            "index",
            "--git-path",
            "refs",
            "--git-path",
            "packed-refs",
        ],
    )?;
    let mut lines = meta.lines();
    let toplevel = lines.next()?;
    let canon = |p: &str| std::fs::canonicalize(p).ok();
    if canon(dir).is_none() || canon(dir) != canon(toplevel) {
        return None;
    }
    let git_paths: Vec<String> = lines.map(str::to_string).collect();
    let full = git_output(dir, &["rev-parse", "HEAD"]).unwrap_or_else(|| String::from("unknown"));
    let short = if full == "unknown" {
        String::from("unknown")
    } else {
        git_output(dir, &["rev-parse", "--short", "HEAD"])
            .unwrap_or_else(|| full.chars().take(7).collect())
    };
    Some(GitProvenance {
        short,
        full,
        git_paths,
    })
}

/// Return whether the worktree is dirty and any UTF-8 witness paths reported
/// by `git status --porcelain -z`. Non-UTF-8 paths still mark `is_dirty = true`
/// even when they cannot be emitted as UTF-8 rerun-if-changed witnesses.
fn git_dirty_state(root: &str) -> Option<GitDirty> {
    let out = std::process::Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .args(["status", "--porcelain", "-z"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let is_dirty = !out.stdout.is_empty();
    let mut witness_paths = Vec::new();
    let mut iter = out.stdout.split(|&b| b == 0);
    while let Some(entry) = iter.next() {
        if entry.len() < 4 {
            continue;
        }
        let x = entry[0];
        let y = entry[1];
        if let Ok(path) = std::str::from_utf8(&entry[3..])
            && !path.is_empty()
        {
            witness_paths.push(path.to_string());
        }
        // Renames/copies emit an extra NUL-terminated original path right after.
        if (matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C'))
            && let Some(orig) = iter.next()
            && let Ok(path) = std::str::from_utf8(orig)
            && !path.is_empty()
        {
            witness_paths.push(path.to_string());
        }
    }
    Some(GitDirty {
        is_dirty,
        witness_paths,
    })
}

fn emit_build_time() {
    let time = utc_now_iso8601().unwrap_or_else(|| String::from("unknown"));
    println!("cargo:rustc-env=CROFT_BUILD_TIME={time}");
}

/// Pure-Rust UTC ISO-8601 timestamp (`YYYY-MM-DDTHH:MM:SSZ`) avoiding a `/bin/date`
/// subprocess on every build script run (Howard Hinnant's civil-from-days algorithm).
fn utc_now_iso8601() -> Option<String> {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(month <= 2);
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z"
    ))
}

/// Declares every input that can move `CROFT_GIT_HASH`: the git metadata the
/// hash reads, and the package files whose edits flip `-dirty`.
///
/// When the tree is already dirty (`D` non-empty), the tree cannot return to
/// clean without either changing git metadata (`HEAD`, `index`, `refs`,
/// `packed-refs`) or modifying/reverting every path in `D` — and therefore in
/// particular any single chosen witness path `w ∈ D`. Watching that single
/// witness path alongside git metadata and config files keeps `CROFT_GIT_HASH`
/// 100% exact across every clean↔dirty transition while letting active edit
/// cycles on all other files skip re-running `build.rs` altogether.
fn watch_provenance_inputs(root: &str, git_paths: &[String], dirty_paths: Option<&[String]>) {
    let base_files = [
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "build_ts_pack.rs",
        "rust-toolchain.toml",
    ];
    for path in git_paths.iter().map(String::as_str).chain(base_files) {
        let path = std::path::Path::new(root).join(path);
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }

    // When clean, watch the whole source trees so the very first edit flips
    // clean -> `-dirty`. When already dirty, watching one witness dirty path
    // (preferring a non-`src/` path so source edits rarely touch it) suffices:
    // reverting that witness reruns build.rs, which either picks the next
    // remaining dirty witness or flips `-dirty` back to clean.
    if let Some(dirty) = dirty_paths.filter(|p| !p.is_empty()) {
        let witness = dirty
            .iter()
            .find(|p| !p.starts_with("src/"))
            .unwrap_or(&dirty[0]);
        let full = std::path::Path::new(root).join(witness);
        let watch = if full.exists() {
            full
        } else {
            full.parent()
                .filter(|p| p.exists())
                .map(std::path::Path::to_path_buf)
                .unwrap_or_else(|| std::path::PathBuf::from(root))
        };
        println!("cargo:rerun-if-changed={}", watch.display());
    } else {
        for dir in ["src", "assets", "tests"] {
            let path = std::path::Path::new(root).join(dir);
            if path.exists() {
                println!("cargo:rerun-if-changed={}", path.display());
            }
        }
    }
}

fn git_output(root: &str, args: &[&str]) -> Option<String> {
    // An inherited `GIT_DIR` (bare-dotfiles shells: `export GIT_DIR=~/.dotfiles`)
    // makes git skip discovery and treat `-C`'s dir as the worktree toplevel:
    // `--show-toplevel` then echoes the question back — satisfying the guard by
    // construction — while HEAD answers from the foreign repo. Only filesystem
    // discovery may speak for this source, so git's env overrides are dropped.
    let out = std::process::Command::new("git")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8(out.stdout).ok()?.trim().to_string())
}
