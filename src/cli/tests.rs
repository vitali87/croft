//! The command line's own tests, moved out of cli.rs (#2062).

use super::*;
use clap::Parser;

/// #282, #375, #853: `--version` renders bare `x.y.z`, provenance lives behind
/// `--build-info` (naming Homebrew installs), and `--build-info` stays valid
/// alongside a subcommand without triggering clap `conflicts_with` panics.
#[test]
fn version_and_build_info_provenance() {
    use crate::update_check::InstallSource;

    <Cli as clap::CommandFactory>::command().debug_assert();

    // Assert on what clap RENDERS, not just the constant, so regressing the
    // `version = VERSION` attribute fails even if constants stay right (#282).
    let rendered = <Cli as clap::CommandFactory>::command().render_version();
    assert_eq!(
        rendered.trim(),
        format!("croft {}", env!("CARGO_PKG_VERSION")),
        "--version must render a bare x.y.z"
    );
    assert!(
        !rendered.contains('('),
        "provenance must not ride along on --version: {rendered:?}"
    );
    assert_eq!(VERSION, env!("CARGO_PKG_VERSION"));
    assert!(VERBOSE_VERSION.starts_with(VERSION));
    assert!(
        VERBOSE_VERSION.contains(env!("CROFT_GIT_HASH")),
        "--build-info still carries the short hash: {VERBOSE_VERSION:?}"
    );

    // #375: package-manager install provenance on `--build-info`.
    let brew = build_info_line(InstallSource::Homebrew);
    assert!(
        brew.starts_with(VERBOSE_VERSION.trim_end_matches(')')),
        "{brew}"
    );
    assert!(brew.ends_with(", installed with Homebrew)"), "{brew}");
    assert_eq!(build_info_line(InstallSource::SelfManaged), VERBOSE_VERSION);

    assert!(!Cli::try_parse_from(["croft"]).unwrap().build_info);
    assert!(
        Cli::try_parse_from(["croft", "--build-info"])
            .unwrap()
            .build_info
    );
    // #853: `--build-info` beside a subcommand still parses; `run` answers it first.
    let cli = Cli::try_parse_from(["croft", "--build-info", "demo"]).unwrap();
    assert!(cli.build_info);
    assert!(matches!(cli.command, Some(CliCommand::Demo { tour: None })));
}

/// `--build-info`'s entry in rendered `help`, from its flag to the line
/// that opens the next option (`-x, --flag` or `--flag`), or to the end.
fn build_info_entry(help: &str) -> &str {
    let start = help.find("--build-info").expect("--build-info is listed");
    let entry = &help[start..];
    let mut end = entry.find('\n').map_or(entry.len(), |i| i + 1);
    for line in entry[end..].split_inclusive('\n') {
        if line.trim_start().starts_with('-') {
            break;
        }
        end += line.len();
    }
    &entry[..end]
}

/// #853, #1172: `-h` shows only `--build-info`'s summary, `--help` keeps the
/// user-facing caveat, and no help page (top-level or subcommand) leaks clap
/// internals, Rust type names, or unquoted `#NNN` issue citations.
#[test]
fn help_pages_keep_maintainer_notes_and_issue_citations_out() {
    let long_help = <Cli as clap::CommandFactory>::command()
        .render_long_help()
        .to_string();
    let long_entry = build_info_entry(&long_help);
    assert!(
        long_entry.contains("ignores that subcommand"),
        "the user-facing caveat stays: {long_entry}"
    );
    for leak in ["clap", "conflicts_with", "assert", "(#"] {
        assert!(
            !long_entry.contains(leak),
            "{leak:?} leaked into --build-info's long help: {long_entry}"
        );
    }

    let short_help = <Cli as clap::CommandFactory>::command()
        .render_help()
        .to_string();
    let short_entry = build_info_entry(&short_help);
    assert!(short_entry.contains("build provenance"), "{short_entry}");
    for absent in ["subcommand", "clap", "conflicts_with", "(#"] {
        assert!(
            !short_entry.contains(absent),
            "{absent:?} does not belong in -h's --build-info line: {short_entry}"
        );
    }

    // A backticked `#579` is an input example (`croft pr`), not an issue citation.
    fn issue_ref(help: &str) -> Option<&str> {
        help.match_indices('#').find_map(|(i, _)| {
            let digits = help[i + 1..].bytes().take_while(u8::is_ascii_digit).count();
            let quoted = help[..i].ends_with('`');
            (digits >= 3 && !quoted).then(|| &help[i..i + 1 + digits])
        })
    }
    fn walk(cmd: &mut clap::Command, path: &str) {
        let help = cmd.render_long_help().to_string();
        for leak in [
            "clap",
            "conflicts_with",
            "runtime assert",
            "OsString",
            "`String`",
        ] {
            assert!(
                !help.contains(leak),
                "{leak:?} leaked into `{path} --help`: {help}"
            );
        }
        if let Some(cited) = issue_ref(&help) {
            panic!("`{path} --help` cites issue {cited}: {help}");
        }
        for sub in cmd.get_subcommands_mut() {
            let path = format!("{path} {}", sub.get_name());
            walk(sub, &path);
        }
    }
    assert_eq!(issue_ref("the tour (#377) in"), Some("#377"));
    assert_eq!(issue_ref("PR `#579`, #57, #ab, #"), None);
    let mut cmd = <Cli as clap::CommandFactory>::command();
    cmd.build();
    walk(&mut cmd, "croft");
}

fn typo_error(args: &[&str], base: &Path) -> Option<String> {
    let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
    misspelled_subcommand(&args, base).map(|e| {
        assert_eq!(e.exit_code(), 2, "a usage error, like clap's own");
        e.to_string()
    })
}

/// Misspelled subcommands suggest the nearest command (skipping leading flags
/// and their values), while valid commands, unrelated words, `--`, and
/// existing directories named like a typo are left alone.
#[test]
fn misspelled_subcommand_suggestions_and_exclusions() {
    let dir = tempfile::tempdir().unwrap();

    let typo_cases: &[(&[&str], &[&str], &[&str])] = &[
        (
            &["croft", "atach"],
            &[
                "'atach' is not a croft command or an existing path",
                "a similar subcommand exists: 'attach'",
            ],
            &[],
        ),
        (
            &["croft", "locale-templat", "fr"],
            &["'locale-template'"],
            &[],
        ),
        (
            &["croft", "sync-confg", "devbox"],
            &["'sync-config'"],
            &["'demo'"],
        ),
        (
            &["croft", "--zen", "--open-file", "x.rs", "atach"],
            &["'attach'"],
            &[],
        ),
    ];
    for &(args, expected, forbidden) in typo_cases {
        let msg = typo_error(args, dir.path()).unwrap_or_else(|| panic!("expected typo: {args:?}"));
        for needle in expected {
            assert!(
                msg.contains(needle),
                "{args:?}: missing {needle:?} in {msg}"
            );
        }
        for needle in forbidden {
            assert!(
                !msg.contains(needle),
                "{args:?}: unexpected {needle:?} in {msg}"
            );
        }
    }

    let non_typos: &[&[&str]] = &[
        &["croft"],
        &["croft", "attach"],
        &["croft", "sync-config", "devbox"],
        &["croft", "--open-file", "atach"],
        &["croft", "app"],
        &["croft", "my-project"],
        &["croft", "sub/atach"],
        &["croft", "--", "atach"],
    ];
    for &args in non_typos {
        assert_eq!(typo_error(args, dir.path()), None, "{args:?}");
    }

    // An existing folder named like a typo still opens as a folder.
    std::fs::create_dir(dir.path().join("atach")).unwrap();
    assert_eq!(typo_error(&["croft", "atach"], dir.path()), None);
}

/// #943: opening a file under the current directory (`croft store/store.go`
/// from the repo root) roots the workspace at the current directory rather
/// than shrinking it to the file's immediate subfolder, as Vim, Neovim and
/// Helix do. The root is read from the paths alone, before the first frame,
/// so no project marker is looked for: a file opened from elsewhere, or
/// from a broad directory such as `/`, still roots at its own folder.
#[test]
fn file_in_subfolder_roots_at_cwd_not_subfolder() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();

    // `croft store/store.go` from the root of a Go project.
    let goproj = base.join("goproj");
    std::fs::create_dir_all(goproj.join(".git")).unwrap();
    std::fs::create_dir_all(goproj.join("store")).unwrap();
    std::fs::write(goproj.join("go.mod"), "module example.com/goproj\n").unwrap();
    let store_go = goproj.join("store/store.go");
    std::fs::write(&store_go, "package store\n").unwrap();
    let (root, open, _) =
        resolve_workspace_from(Path::new("store/store.go"), None, &goproj).unwrap();
    assert_eq!(root, goproj);
    assert_eq!(open, Some(store_go.clone()));

    assert_eq!(launch_root(&store_go, &goproj), Some(goproj.clone()));
    let (_, explicit, at) = split_launch_location(
        Path::new("store/store.go"),
        Some(PathBuf::from("store/store.go:12:2")),
        &goproj,
    );
    assert_eq!(at, Some((11, 1)));
    let (root, opened, _) =
        resolve_workspace_from(Path::new("store/store.go"), explicit, &goproj).unwrap();
    assert_eq!(root, goproj);
    assert_eq!(opened, Some(store_go.clone()));

    // A file not written yet in a subfolder keeps the same root.
    let (root, open, _) =
        resolve_workspace_from(Path::new("store/new_file.go"), None, &goproj).unwrap();
    assert_eq!(root, goproj);
    assert_eq!(open, Some(goproj.join("store/new_file.go")));

    // A folder with no project marker at all roots the same way.
    let plain = base.join("plain");
    std::fs::create_dir_all(plain.join("sub")).unwrap();
    let note = plain.join("sub/notes.txt");
    std::fs::write(&note, "hello\n").unwrap();
    let (root, open, _) = resolve_workspace_from(Path::new("sub/notes.txt"), None, &plain).unwrap();
    assert_eq!(root, plain);
    assert_eq!(open, Some(note.clone()));

    // The current directory wins over a repository below it: markers are
    // never looked for.
    let (root, open, _) =
        resolve_workspace_from(Path::new("goproj/store/store.go"), None, &base).unwrap();
    assert_eq!(root, base);
    assert_eq!(open, Some(store_go.clone()));

    // From a directory that does not contain the file, or from `/`, the file
    // roots at its own folder, as a stray document does.
    let other = base.join("elsewhere");
    std::fs::create_dir_all(&other).unwrap();
    let (root, open, _) = resolve_workspace_from(&store_go, None, &other).unwrap();
    assert_eq!(root, goproj.join("store"));
    assert_eq!(open, Some(store_go.clone()));
    let (root, open, _) = resolve_workspace_from(&note, None, Path::new("/")).unwrap();
    assert_eq!(root, plain.join("sub"));
    assert_eq!(open, Some(note));
}

/// #1157: `resolve_workspace` handles directories, existing files (with and
/// without an explicit `--open-file`), unwritten new files in existing folders,
/// `.code-workspace` folder sets, and rejects missing parents or malformed
/// workspace files.
#[test]
fn resolve_workspace_handles_directories_files_new_files_and_code_workspaces() {
    let dir = tempfile::tempdir().unwrap();
    let canon = dir.path().canonicalize().unwrap();

    // Directory stays the workspace root.
    let (root, open, folders) = resolve_workspace(dir.path(), None).unwrap();
    assert_eq!((root, open), (canon.clone(), None));
    assert!(folders.is_none());

    // Existing file roots at its parent and opens itself, unless `--open-file` overrides it.
    let file = dir.path().join("pitch_deck.tex");
    std::fs::write(&file, "hi").unwrap();
    let (root, open, _) = resolve_workspace(&file, None).unwrap();
    assert_eq!(root, canon);
    assert_eq!(open, Some(file.canonicalize().unwrap()));
    let other = dir.path().join("b.rs");
    let (root, open, _) = resolve_workspace(&file, Some(other.clone())).unwrap();
    assert_eq!(root, canon);
    assert_eq!(open, Some(other));

    // #1157: unwritten file (relative or absolute) roots at its folder without touching disk.
    let (root, open, folders) =
        resolve_workspace_from(Path::new("notes.md"), None, dir.path()).unwrap();
    assert_eq!((root, open), (canon.clone(), Some(canon.join("notes.md"))));
    assert!(folders.is_none());
    let (root, open, _) = resolve_workspace(&dir.path().join("todo.txt"), None).unwrap();
    assert_eq!((root, open), (canon.clone(), Some(canon.join("todo.txt"))));
    assert!(!canon.join("notes.md").exists(), "nothing created on disk");
    assert!(!canon.join("todo.txt").exists(), "nothing created on disk");

    // #1157 negative: missing folder, trailing-slash folder, and `..` are refused.
    let missing = dir.path().join("missing-dir/notes.md");
    let err = resolve_workspace(&missing, None).unwrap_err();
    assert!(
        format!("{err:#}").contains(&missing.display().to_string()),
        "{err:#}"
    );
    for typed in ["no-such-dir/notes.md", "new-dir/", "no-such-dir/.."] {
        let err = resolve_workspace_from(Path::new(typed), None, dir.path()).unwrap_err();
        assert!(
            format!("{err:#}").contains("resolving workspace path"),
            "{typed}: {err:#}"
        );
    }

    // `.code-workspace` opens as a multi-folder set; malformed JSON is a launch error.
    let a = dir.path().join("alpha");
    let b = dir.path().join("beta");
    std::fs::create_dir(&a).unwrap();
    std::fs::create_dir(&b).unwrap();
    let ws_file = dir.path().join("p.code-workspace");
    crate::workspace::write_workspace_file(&ws_file, &[a.clone(), b.clone()]).unwrap();
    let (root, open, folders) = resolve_workspace(&ws_file, None).unwrap();
    assert_eq!(root, a.canonicalize().unwrap(), "first folder is primary");
    assert_eq!(open, None, "a workspace file is not an open-file");
    let definition = folders.unwrap();
    assert_eq!(definition.path, ws_file.canonicalize().unwrap());
    assert_eq!(definition.folders, [root, b.canonicalize().unwrap()]);

    // A file with just one folder still owns a launch block, and must
    // not pick up the primary directory's saved secondary folders.
    std::fs::write(
        &ws_file,
        r#"{"folders":[{"name":"Server","path":"alpha"}],"launch":{"compounds":[]}}"#,
    )
    .unwrap();
    let (primary, _, opened) = resolve_workspace(&ws_file, None).unwrap();
    let opened = opened.unwrap();
    assert_eq!(opened.names[&primary], "Server");
    assert!(opened.launch.unwrap()["compounds"].is_array());

    let bad = dir.path().join("bad.code-workspace");
    std::fs::write(&bad, "{ nope").unwrap();
    assert!(resolve_workspace(&bad, None).is_err());
}

/// #1193, #1035: relative files belong to the workspace, even if the
/// launching shell can see a different file with the same name.
#[test]
fn resolve_workspace_anchors_relative_open_file_under_workspace() {
    let dir = tempfile::tempdir().unwrap();
    let ws = dir.path().join("rn");
    std::fs::create_dir_all(ws.join("pkg")).unwrap();
    std::fs::write(ws.join("pkg/util.py"), "x = 1\n").unwrap();
    let util = ws.join("pkg/util.py").canonicalize().unwrap();

    let rel = Some(PathBuf::from("pkg/util.py"));
    let (_, open, _) = resolve_workspace_from(Path::new("."), rel.clone(), &ws).unwrap();
    assert_eq!(open, Some(util.clone()), "from the workspace root");
    let (root, open, _) = resolve_workspace_from(Path::new("rn"), rel, dir.path()).unwrap();
    assert_eq!(root, ws.canonicalize().unwrap());
    assert_eq!(open, Some(util), "from another directory");

    // A matching file in the shell directory must never take precedence.
    std::fs::write(dir.path().join("notes.md"), "").unwrap();
    std::fs::write(ws.join("notes.md"), "").unwrap();
    let (_, open, _) =
        resolve_workspace_from(Path::new("rn"), Some(PathBuf::from("notes.md")), dir.path())
            .unwrap();
    assert_eq!(open, Some(root.join("notes.md")));

    // An absolute path can still explicitly open a file outside the workspace.
    let abs = dir.path().join("notes.md").canonicalize().unwrap();
    let (_, open, _) =
        resolve_workspace_from(Path::new("rn"), Some(abs.clone()), dir.path()).unwrap();
    assert_eq!(open, Some(abs));
    std::fs::write(dir.path().join("new.rs"), "unrelated").unwrap();
    let (root, open, _) =
        resolve_workspace_from(Path::new("rn"), Some(PathBuf::from("new.rs")), dir.path()).unwrap();
    assert_eq!(open, Some(root.join("new.rs")));
}

/// #1606, #1157: `file:line[:col]` launch locations work on PATH, `--open-file`
/// under a workspace folder, and `--open-file` under a `.code-workspace`'s
/// primary folder, while literal existing paths, explicit `--open-file`, and
/// missing files keep their original meaning.
#[test]
fn split_launch_location_parses_file_line_col_and_preserves_literal_paths() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::write(root.join("big.txt"), "a\nb\n").unwrap();
    std::fs::write(root.join("a:1"), "x\n").unwrap();

    // PATH `file:line` and `--open-file file:line:col`.
    let (path, open_file, at) = split_launch_location(Path::new("big.txt:150"), None, &root);
    assert_eq!(at, Some((149, 0)));
    let (ws, open_file, _) = resolve_workspace_from(&path, open_file, &root).unwrap();
    assert_eq!((ws, open_file), (root.clone(), Some(root.join("big.txt"))));

    let (path, open_file, at) =
        split_launch_location(Path::new("."), Some(PathBuf::from("big.txt:150:3")), &root);
    assert_eq!(at, Some((149, 2)));
    let (ws, open_file, _) = resolve_workspace_from(&path, open_file, &root).unwrap();
    assert_eq!((ws, open_file), (root.clone(), Some(root.join("big.txt"))));

    // Relative `--open-file` location under a workspace directory from outside.
    let proj = root.join("proj");
    std::fs::create_dir_all(proj.join("src")).unwrap();
    std::fs::write(proj.join("src/main.rs"), "fn main() {}\n").unwrap();
    // A second tree in the shell directory must not capture the position.
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/main.rs"), "wrong project").unwrap();
    let (_, open_file, at) =
        split_launch_location(&proj, Some(PathBuf::from("src/main.rs:1:4")), &root);
    assert_eq!(open_file, Some(proj.join("src/main.rs")));
    assert_eq!(at, Some((0, 3)));

    // Relative `--open-file` location under a `.code-workspace` primary folder.
    let ws_file = root.join("p.code-workspace");
    crate::workspace::write_workspace_file(&ws_file, std::slice::from_ref(&proj)).unwrap();
    let (path, open_file, at) =
        split_launch_location(&ws_file, Some(PathBuf::from("src/main.rs:10")), &root);
    assert_eq!(path, ws_file);
    assert_eq!(open_file, Some(proj.join("src/main.rs")));
    assert_eq!(at, Some((9, 0)));

    // When the literal name exists in the workspace, a positional suffix
    // that would match a file in the shell directory stays literal.
    std::fs::write(proj.join("src/main.rs:10"), "literal").unwrap();
    let (path, open_file, at) =
        split_launch_location(&ws_file, Some(PathBuf::from("src/main.rs:10")), &root);
    let (_, open, _) = resolve_workspace_from(&path, open_file, &root).unwrap();
    assert_eq!((open, at), (Some(proj.join("src/main.rs:10")), None));

    // Negative cases: literal `a:1`, `.`, explicit `--open-file`, missing files.
    assert_eq!(
        split_launch_location(Path::new("a:1"), None, &root),
        (PathBuf::from("a:1"), None, None)
    );
    assert_eq!(
        split_launch_location(Path::new("."), None, &root),
        (PathBuf::from("."), None, None)
    );
    let (_, open_file, at) =
        split_launch_location(Path::new("big.txt:9"), Some(PathBuf::from("a:1")), &root);
    assert_eq!((open_file, at), (Some(PathBuf::from("a:1")), None));
    assert_eq!(
        split_launch_location(Path::new("nope.txt:9"), None, &root),
        (PathBuf::from("nope.txt:9"), None, None)
    );
    let (_, open, _) = resolve_workspace_from(Path::new("nope.txt:9"), None, &root).unwrap();
    assert_eq!(open, Some(root.join("nope.txt:9")));

    // Single-pass launch resolution matches the split + resolve semantics.
    let launch =
        resolve_launch_workspace(&proj, Some(PathBuf::from("src/main.rs:1:4")), &root).unwrap();
    assert_eq!(
        (
            launch.root,
            launch.open_file,
            launch.workspace.is_some(),
            launch.open_at
        ),
        (
            proj.clone(),
            Some(proj.join("src/main.rs")),
            false,
            Some((0, 3))
        )
    );
    let launch =
        resolve_launch_workspace(&ws_file, Some(PathBuf::from("src/main.rs:10")), &root).unwrap();
    assert!(launch.workspace.is_some());
    assert_eq!(
        (launch.root, launch.open_file, launch.open_at),
        (proj.clone(), Some(proj.join("src/main.rs:10")), None)
    );
    let launch = resolve_launch_workspace(Path::new("big.txt:150"), None, &root).unwrap();
    assert_eq!(
        (launch.root, launch.open_file, launch.open_at),
        (root.clone(), Some(root.join("big.txt")), Some((149, 0)))
    );
    assert!(resolve_workspace_from(Path::new("nope/x.txt:9"), None, &root).is_err());
}

/// Top-level arguments and basic subcommands (`pr`, `demo`, `ls`, `keys`,
/// `hook`) parse their flags, defaults, and conflicts.
#[test]
fn parses_root_args_pr_demo_ls_keys_and_hook() {
    use crossterm::event::KeyEventKind;

    let cli = Cli::parse_from(["croft"]);
    assert!(cli.path.is_none() && cli.command.is_none());
    let cli = Cli::parse_from(["croft", "/tmp"]);
    assert_eq!(cli.path, Some(PathBuf::from("/tmp")));
    assert!(cli.command.is_none());

    let cli = Cli::try_parse_from(["croft", "pr", "#579"]).unwrap();
    assert!(matches!(cli.command, Some(CliCommand::Pr { ref number }) if number == "#579"));
    assert!(
        Cli::try_parse_from(["croft", "pr"]).is_err(),
        "pr number is required"
    );

    assert!(matches!(
        Cli::try_parse_from(["croft", "demo"]).unwrap().command,
        Some(CliCommand::Demo { tour: None })
    ));
    assert!(matches!(
        Cli::try_parse_from(["croft", "demo", "--tour", "mine.json"])
            .unwrap()
            .command,
        Some(CliCommand::Demo { tour: Some(p) }) if p == Path::new("mine.json")
    ));

    assert!(matches!(
        Cli::parse_from(["croft", "ls"]).command,
        Some(CliCommand::Ls)
    ));

    assert!(matches!(
        Cli::parse_from(["croft", "keys"]).command,
        Some(CliCommand::Keys { mouse: false })
    ));
    assert!(matches!(
        Cli::parse_from(["croft", "keys", "--mouse"]).command,
        Some(CliCommand::Keys { mouse: true })
    ));
    assert_eq!(key_kind_label(KeyEventKind::Press), "Press");
    assert_eq!(key_kind_label(KeyEventKind::Repeat), "Repeat");
    assert_eq!(key_kind_label(KeyEventKind::Release), "Release");

    assert!(matches!(
        Cli::try_parse_from(["croft", "hook", "install", "--global", "--uninstall"])
            .unwrap()
            .command,
        Some(CliCommand::Hook {
            action: HookAction::Install {
                global: true,
                project: false,
                uninstall: true,
            }
        })
    ));
    assert!(matches!(
        Cli::try_parse_from(["croft", "hook", "claude-code"])
            .unwrap()
            .command,
        Some(CliCommand::Hook {
            action: HookAction::ClaudeCode
        })
    ));
    assert!(Cli::try_parse_from(["croft", "hook", "install", "--global", "--project"]).is_err());
}

/// `setup-terminal` and `setup-iterm2` accept defaults, explicit overrides,
/// and short `-y`.
#[test]
fn parses_setup_terminal_and_iterm2_defaults_and_overrides() {
    let cli = Cli::parse_from(["croft", "setup-terminal"]);
    assert!(cli.path.is_none());
    match cli.command {
        Some(CliCommand::SetupTerminal { font, size, yes }) => {
            assert_eq!(font, SETUP_FONT_PS_NAME);
            assert_eq!(size, SETUP_FONT_SIZE);
            assert!(!yes);
        }
        other => panic!("expected SetupTerminal, got {other:?}"),
    }
    match Cli::parse_from([
        "croft",
        "setup-terminal",
        "--font",
        "FiraCodeNFM-Regular",
        "--size",
        "14",
        "--yes",
    ])
    .command
    {
        Some(CliCommand::SetupTerminal { font, size, yes }) => {
            assert_eq!(font, "FiraCodeNFM-Regular");
            assert_eq!(size, 14);
            assert!(yes);
        }
        other => panic!("expected SetupTerminal, got {other:?}"),
    }
    assert!(matches!(
        Cli::parse_from(["croft", "setup-terminal", "-y"]).command,
        Some(CliCommand::SetupTerminal { yes: true, .. })
    ));

    match Cli::parse_from(["croft", "setup-iterm2"]).command {
        Some(CliCommand::SetupIterm2 {
            font,
            nonascii,
            size,
            yes,
        }) => {
            assert_eq!(font, ITERM2_FONT_PS_NAME);
            assert_eq!(nonascii, ITERM2_NONASCII_PS_NAME);
            assert_eq!(size, ITERM2_FONT_SIZE);
            assert!(!yes);
        }
        other => panic!("expected SetupIterm2, got {other:?}"),
    }
    match Cli::parse_from([
        "croft",
        "setup-iterm2",
        "--font",
        "FiraCodeNFM-Reg",
        "--nonascii",
        "SymbolsNFM",
        "--size",
        "15",
        "-y",
    ])
    .command
    {
        Some(CliCommand::SetupIterm2 {
            font,
            nonascii,
            size,
            yes,
        }) => {
            assert_eq!(font, "FiraCodeNFM-Reg");
            assert_eq!(nonascii, "SymbolsNFM");
            assert_eq!(size, 15);
            assert!(yes);
        }
        other => panic!("expected SetupIterm2, got {other:?}"),
    }
}

/// `attach`, `remote`, and `session-host` parse paths, session IDs, `--solo`,
/// `--build`, probe/serve modes, and trailing inner command args.
#[test]
fn parses_attach_remote_and_session_host_subcommands() {
    assert!(matches!(
        Cli::parse_from(["croft", "attach"]).command,
        Some(CliCommand::Attach {
            path: None,
            session: None,
            solo: false,
        })
    ));
    match Cli::parse_from(["croft", "attach", "/work"]).command {
        Some(CliCommand::Attach { path, solo, .. }) => {
            assert_eq!(path, Some(PathBuf::from("/work")));
            assert!(!solo);
        }
        other => panic!("expected Attach, got {other:?}"),
    }
    match Cli::parse_from(["croft", "attach", "--session", "0db7-a1b2"]).command {
        Some(CliCommand::Attach {
            path: None,
            session,
            solo: false,
        }) => assert_eq!(session.as_deref(), Some("0db7-a1b2")),
        other => panic!("expected Attach --session, got {other:?}"),
    }
    match Cli::parse_from(["croft", "attach", "--solo", "/work"]).command {
        Some(CliCommand::Attach { path, solo, .. }) => {
            assert_eq!(path, Some(PathBuf::from("/work")));
            assert!(solo);
        }
        other => panic!("expected Attach --solo, got {other:?}"),
    }

    assert!(matches!(
        Cli::parse_from(["croft", "remote", "reasoner"]).command,
        Some(CliCommand::Remote {
            solo: false,
            build: false,
            ..
        })
    ));
    match Cli::parse_from(["croft", "remote", "reasoner", "/work", "--solo"]).command {
        Some(CliCommand::Remote {
            host, path, solo, ..
        }) => {
            assert_eq!(host, "reasoner");
            assert_eq!(path.as_deref(), Some("/work"));
            assert!(solo);
        }
        other => panic!("expected Remote, got {other:?}"),
    }
    assert!(matches!(
        Cli::parse_from(["croft", "remote", "reasoner", "--build"]).command,
        Some(CliCommand::Remote { build: true, .. })
    ));

    assert!(matches!(
        Cli::parse_from(["croft", "session-host", "--probe"]).command,
        Some(CliCommand::SessionHost {
            probe: true,
            serve: false,
            ..
        })
    ));
    match Cli::parse_from([
        "croft",
        "session-host",
        "--serve",
        "--socket",
        "/x/s.mux.sock",
        "--workspace",
        "/work/repo",
        "--",
        "croft",
        "/work/repo",
    ])
    .command
    {
        Some(CliCommand::SessionHost {
            probe,
            serve,
            socket,
            workspace,
            ephemeral,
            inner,
        }) => {
            assert!(!probe && serve && !ephemeral);
            assert_eq!(socket, Some(PathBuf::from("/x/s.mux.sock")));
            assert_eq!(workspace, Some(PathBuf::from("/work/repo")));
            assert_eq!(inner, ["croft", "/work/repo"]);
        }
        other => panic!("expected SessionHost, got {other:?}"),
    }
}

/// `collab-relay` and `collab-agent` parse socket, probe/ensure, workspace,
/// and optional agent name flags.
#[test]
fn parses_collab_relay_and_agent_subcommands() {
    match Cli::parse_from(["croft", "collab-relay", "--socket", "/x/s.collab.sock"]).command {
        Some(CliCommand::CollabRelay {
            socket,
            probe,
            ensure,
        }) => {
            assert_eq!(socket, Some(PathBuf::from("/x/s.collab.sock")));
            assert!(!probe && !ensure);
        }
        other => panic!("expected CollabRelay, got {other:?}"),
    }
    assert!(matches!(
        Cli::parse_from(["croft", "collab-relay", "--probe"]).command,
        Some(CliCommand::CollabRelay { probe: true, .. })
    ));
    assert!(matches!(
        Cli::parse_from(["croft", "collab-relay", "--ensure", "--socket", "/x/s.sock"]).command,
        Some(CliCommand::CollabRelay { ensure: true, .. })
    ));

    match Cli::parse_from([
        "croft",
        "collab-agent",
        "--workspace",
        "/w",
        "--name",
        "bot",
    ])
    .command
    {
        Some(CliCommand::CollabAgent { workspace, name }) => {
            assert_eq!(workspace, PathBuf::from("/w"));
            assert_eq!(name.as_deref(), Some("bot"));
        }
        other => panic!("expected CollabAgent, got {other:?}"),
    }
    assert!(matches!(
        Cli::parse_from(["croft", "collab-agent", "--workspace", "/w"]).command,
        Some(CliCommand::CollabAgent { name: None, .. })
    ));
}

/// `web` parses listener/TLS/token flags and enforces `--tls` arity and `--off`
/// exclusions.
#[test]
fn parses_web_subcommand_flags_and_conflicts() {
    assert!(matches!(
        Cli::try_parse_from(["croft", "web"]).unwrap().command,
        Some(CliCommand::Web {
            workspace: None,
            bind: None,
            tls: None,
            rotate_token: false,
            off: false,
        })
    ));
    match Cli::try_parse_from([
        "croft",
        "web",
        "/w",
        "--bind",
        "0.0.0.0:9000",
        "--tls",
        "c.pem",
        "k.pem",
    ])
    .unwrap()
    .command
    {
        Some(CliCommand::Web {
            workspace,
            bind,
            tls,
            ..
        }) => {
            assert_eq!(workspace.as_deref(), Some(Path::new("/w")));
            assert_eq!(bind, Some("0.0.0.0:9000".parse().unwrap()));
            assert_eq!(
                tls,
                Some(vec![PathBuf::from("c.pem"), PathBuf::from("k.pem")])
            );
        }
        other => panic!("expected Web, got {other:?}"),
    }
    assert!(matches!(
        Cli::try_parse_from(["croft", "web", "--rotate-token"])
            .unwrap()
            .command,
        Some(CliCommand::Web {
            rotate_token: true,
            ..
        })
    ));
    assert!(matches!(
        Cli::try_parse_from(["croft", "web", "--off"])
            .unwrap()
            .command,
        Some(CliCommand::Web { off: true, .. })
    ));
    assert!(Cli::try_parse_from(["croft", "web", "--tls", "c.pem"]).is_err());
    assert!(Cli::try_parse_from(["croft", "web", "--off", "--bind", "127.0.0.1:1"]).is_err());
    assert!(Cli::try_parse_from(["croft", "web", "--off", "--rotate-token"]).is_err());
}

/// #1908: `pair` parses defaults, `--off`, `--repl` with a task, and valid
/// providers; refuses a positional task without `--repl` (hiding it from
/// `--help`) and unknown providers.
#[test]
fn parses_pair_subcommand_flags_repl_task_and_providers() {
    assert!(matches!(
        Cli::parse_from(["croft", "pair"]).command,
        Some(CliCommand::Pair {
            workspace: None,
            model: None,
            name: None,
            task: None,
            provider: None,
            base_url: None,
            api: None,
            max_tokens: None,
            context: None,
            reasoning: None,
            timeout: None,
            endpoint: None,
            off: false,
            repl: false,
            ..
        })
    ));
    assert!(matches!(
        Cli::parse_from(["croft", "pair", "--off"]).command,
        Some(CliCommand::Pair { off: true, .. })
    ));
    match Cli::parse_from([
        "croft",
        "pair",
        "--workspace",
        "/w",
        "--model",
        "claude-haiku-4-5-20251001",
        "--name",
        "navigator",
        "--repl",
        "fix the loop in src/f.rs",
    ])
    .command
    {
        Some(CliCommand::Pair {
            workspace,
            model,
            name,
            task,
            provider: None,
            endpoint: None,
            base_url: None,
            context: None,
            api: None,
            max_tokens: None,
            reasoning: None,
            timeout: None,
            off: false,
            repl: true,
            ..
        }) => {
            assert_eq!(workspace, Some(PathBuf::from("/w")));
            assert_eq!(model.as_deref(), Some("claude-haiku-4-5-20251001"));
            assert_eq!(name.as_deref(), Some("navigator"));
            assert_eq!(task.as_deref(), Some("fix the loop in src/f.rs"));
        }
        other => panic!("expected Pair, got {other:?}"),
    }

    // #1908: positional task requires `--repl` and is hidden from `croft pair --help`.
    let err = Cli::try_parse_from(["croft", "pair", "explain check_loop"])
        .expect_err("a task without --repl is refused");
    assert_eq!(err.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    let mut cmd = <Cli as clap::CommandFactory>::command();
    let help = cmd
        .find_subcommand_mut("pair")
        .expect("pair subcommand")
        .render_long_help()
        .to_string();
    for absent in ["TASK", "first task"] {
        assert!(
            !help.contains(absent),
            "{absent:?} is offered by `croft pair --help`: {help}"
        );
    }

    // Valid `--provider ollama --base-url` vs unknown provider.
    match Cli::parse_from([
        "croft",
        "pair",
        "--provider",
        "ollama",
        "--base-url",
        "http://localhost:11434",
        "--model",
        "qwen3-coder:30b",
    ])
    .command
    {
        Some(CliCommand::Pair {
            provider,
            base_url,
            model,
            ..
        }) => {
            assert_eq!(provider.as_deref(), Some("ollama"));
            assert_eq!(base_url.as_deref(), Some("http://localhost:11434"));
            assert_eq!(model.as_deref(), Some("qwen3-coder:30b"));
        }
        other => panic!("expected Pair, got {other:?}"),
    }
    assert!(Cli::try_parse_from(["croft", "pair", "--provider", "openai"]).is_err());
}

/// Sampler flags are optional and only carried when given.
#[test]
fn pair_sampler_flags_are_optional() {
    let cli = Cli::parse_from([
        "croft",
        "pair",
        "--temperature",
        "0",
        "--top-k",
        "1",
        "--presence-penalty",
        "-0.5",
    ]);
    match cli.command {
        Some(CliCommand::Pair { sampler, .. }) => {
            assert_eq!(sampler.temperature, Some(0.0));
            assert_eq!(sampler.top_k, Some(1));
            assert_eq!(sampler.presence_penalty, Some(-0.5));
            assert!(sampler.top_p.is_none() && sampler.seed.is_none());
        }
        _ => panic!("expected Pair"),
    }
    let cli = Cli::parse_from(["croft", "pair"]);
    match cli.command {
        Some(CliCommand::Pair { sampler, .. }) => assert!(sampler.temperature.is_none()),
        _ => panic!("expected Pair"),
    }
}

/// The default caret name follows the backend; a user-chosen name survives
/// provider switches and an explicit `--name` wins.
#[test]
fn pair_default_seat_name_follows_backend() {
    for (label, explicit, recorded, provider, want) in [
        ("default claude", None, None, None, "claude"),
        ("default local", None, None, Some("ollama"), "local"),
        (
            "claude switched to local",
            None,
            Some("claude"),
            Some("ollama"),
            "local",
        ),
        (
            "local switched back to claude",
            None,
            Some("local"),
            None,
            "claude",
        ),
        (
            "custom name survives switch",
            None,
            Some("ada"),
            Some("ollama"),
            "ada",
        ),
        (
            "explicit --name wins",
            Some("claude"),
            Some("local"),
            Some("ollama"),
            "claude",
        ),
    ] {
        assert_eq!(
            pair_seat_name(explicit.map(String::from), recorded, provider, None),
            want,
            "{label}"
        );
    }
}

/// `--base-url` implies the `local` provider, `local`/`ollama` default to
/// `http://localhost:11434`, trailing slashes are stripped, and malformed
/// endpoints are refused at activation time.
#[test]
fn pair_provider_resolution_normalisation_and_validation() {
    for (label, provider, base_url, want_provider, want_url) in [
        (
            "bare base-url implies local",
            None,
            Some("http://x:1234"),
            Some("local"),
            Some("http://x:1234"),
        ),
        (
            "local defaults endpoint",
            Some("local"),
            None,
            Some("local"),
            Some("http://localhost:11434"),
        ),
        (
            "ollama alias defaults endpoint",
            Some("ollama"),
            None,
            Some("local"),
            Some("http://localhost:11434"),
        ),
        ("plain claude records neither", None, None, None, None),
        (
            "trailing slash normalised",
            None,
            Some("http://localhost:11434/"),
            Some("local"),
            Some("http://localhost:11434"),
        ),
    ] {
        let (p, b) =
            resolve_pair_provider(provider.map(String::from), base_url.map(String::from)).unwrap();
        assert_eq!(
            (p.as_deref(), b.as_deref()),
            (want_provider, want_url),
            "{label}"
        );
    }

    // Per WHATWG URL parsing, extra authority slashes are skipped (`v1` is host).
    assert!(resolve_pair_provider(None, Some(String::from("https:///v1"))).is_ok());

    for (label, bad_url) in [
        ("schemeless endpoint", "localhost:11434"),
        ("empty host", "https://"),
        ("whitespace in host", "http://local host:1"),
        ("malformed port", "http://x:99999999"),
    ] {
        assert!(
            resolve_pair_provider(None, Some(String::from(bad_url))).is_err(),
            "{label} ({bad_url:?}) must be refused"
        );
    }
}

/// The default caret name follows the backend; a chosen name is kept.
#[test]
fn the_default_seat_name_follows_the_backend() {
    assert_eq!(pair_seat_name(None, None, None, None), "claude");
    assert_eq!(pair_seat_name(None, None, Some("ollama"), None), "local");
    // A claude record switched to a local endpoint, and back.
    assert_eq!(
        pair_seat_name(None, Some("claude"), Some("ollama"), None),
        "local"
    );
    assert_eq!(pair_seat_name(None, Some("local"), None, None), "claude");
    // The same kind of backend keeps its recorded name (its saved conversation
    // is keyed by it): a local record named `claude` stays `claude`.
    assert_eq!(
        pair_seat_name(None, Some("claude"), Some("local"), Some("ollama")),
        "claude"
    );
    assert_eq!(
        pair_seat_name(None, Some("local"), None, Some("claude")),
        "local"
    );
    // Names the user chose survive a provider switch, and --name wins.
    assert_eq!(
        pair_seat_name(None, Some("ada"), Some("ollama"), None),
        "ada"
    );
    assert_eq!(
        pair_seat_name(Some("claude".into()), Some("local"), Some("ollama"), None),
        "claude"
    );
}

#[test]
fn endpoint_names_a_server_from_the_list() {
    let cli = Cli::parse_from([
        "croft",
        "pair",
        "--endpoint",
        "opencode",
        "--model",
        "glm-5.3-flash",
    ]);
    match cli.command {
        Some(CliCommand::Pair {
            endpoint,
            provider,
            base_url,
            ..
        }) => {
            assert_eq!(endpoint.as_deref(), Some("opencode"));
            assert!(provider.is_none() && base_url.is_none());
        }
        _ => panic!("expected Pair"),
    }
}
