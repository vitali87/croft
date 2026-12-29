//! remote.rs's own tests, moved out of remote.rs (#2062).

use super::*;

/// A fake `ssh` for this test thread: it drops ssh's own flags and the
/// host, then runs the remote command locally with `home` as `$HOME`.
#[cfg(unix)]
pub(super) fn fake_ssh(dir: &Path, home: &Path) {
    crate::proc::stand_in_script(dir, "ssh", &fake_ssh_body(home));
}

/// [`fake_ssh`]'s script: drop ssh's own flags and the host, then run the
/// remote command with `home` as `$HOME`, and without this machine's
/// `XDG_CONFIG_HOME`, which GitHub's own runners set and a remote never sees.
#[cfg(unix)]
fn fake_ssh_script(home: &Path) -> String {
    format!("#!/bin/sh\n{}", fake_ssh_body(home))
}

/// [`fake_ssh_script`] after its `#!` line.
#[cfg(unix)]
pub(super) fn fake_ssh_body(home: &Path) -> String {
    format!(
        "while [ $# -gt 0 ]; do case \"$1\" in -S|-o) shift 2;; -*) shift;; *) break;; esac; done\nshift\nunset XDG_CONFIG_HOME\nHOME='{}' exec sh -c \"$*\"\n",
        home.display()
    )
}

/// [`fake_ssh`], still open for writing for `hold`, the way a test's
/// freshly written script is while another test thread forks: running it
/// fails with "Text file busy" until the writer lets go (#2560).
#[cfg(unix)]
fn busy_fake_ssh(dir: &Path, home: &Path, hold: std::time::Duration) {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt;
    let shim = dir.join("ssh");
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(&shim)
        .unwrap();
    f.write_all(fake_ssh_script(home).as_bytes()).unwrap();
    f.flush().unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(hold);
        drop(f);
    });
    crate::proc::stand_in("ssh", shim);
}

fn report(path: &str, host: Option<&str>) -> CwdReport {
    (PathBuf::from(path), host.map(str::to_string))
}

fn args_of(cmd: &Command) -> Vec<String> {
    cmd.get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

/// Stage a remote source dir holding both legitimate content and every
/// kind of junk a previous croft could have left behind.
fn staged_remote_source(home: &Path) -> PathBuf {
    let source = home.join(".cache/croft/source");
    std::fs::create_dir_all(source.join("target/remote-fast")).unwrap();
    std::fs::create_dir_all(source.join("target.noindex/debug")).unwrap();
    std::fs::create_dir_all(source.join(".cargo")).unwrap();
    std::fs::write(source.join(".cargo/config.toml"), "[build]\njobs = 1\n").unwrap();
    std::fs::write(source.join("build.rs"), "fn main() {}").unwrap();
    std::fs::create_dir_all(source.join("src")).unwrap();
    std::fs::write(source.join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(source.join("Cargo.toml"), "[package]\n").unwrap();
    source
}

fn assert_prep_outcome(source: &Path) {
    assert!(
        source.join("target/remote-fast").is_dir(),
        "removing the remote's own target/ would force a from-scratch rebuild every install"
    );
    assert!(
        source.join("src/main.rs").is_file() && source.join("Cargo.toml").is_file(),
        "inputs present in the local checkout must survive: deleting them re-ships \
             everything and yanks the tree out from under a concurrent cargo install"
    );
    assert!(
        !source.join("target.noindex").exists(),
        "the artifact tree a previous croft shipped must be reclaimed"
    );
    assert!(
        !source.join(".cargo").exists(),
        "a stale dotfile like .cargo/config.toml would silently reconfigure every later remote build"
    );
    assert!(
        !source.join("build.rs").exists(),
        "an input no longer in the local checkout must not survive on the remote (tar never deletes)"
    );
}

/// #2715, #2716: background live re-push and closing an unused master never
/// touch the terminal (stdin/stdout/stderr are all redirected to `/dev/null`),
/// and closing removes the socket directory.
#[cfg(target_os = "linux")]
#[test]
fn background_repush_and_close_master_never_touch_the_terminal() {
    let bin = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    fake_ssh(bin.path(), home.path());
    let rsync = crate::proc::record_runs(bin.path(), "rsync");
    let local = bin.path().join("keybindings.json");
    std::fs::write(&local, "[]\n").unwrap();
    let keybindings = *crate::config_sync::SYNCABLE
        .iter()
        .find(|s| s.name == "keybindings.json")
        .unwrap();
    let result = push_over_bulk_lane(
        "box",
        &bin.path().join("ctl"),
        &[(keybindings, local)],
        &bin.path().join("config-sync.json"),
    );
    assert!(result.failed.is_empty(), "{:?}", result.failed);
    let runs = rsync.lines();
    assert_eq!(runs.len(), 1, "one file, one rsync: {runs:?}");
    assert!(
        runs[0].ends_with("| stdin /dev/null | stdout /dev/null | stderr /dev/null"),
        "{runs:?}"
    );

    let close_bin = tempfile::tempdir().unwrap();
    let ssh = crate::proc::record_runs(close_bin.path(), "ssh");
    let socket_dir = close_bin.path().join("socket");
    std::fs::create_dir(&socket_dir).unwrap();
    close_master(AdoptedMaster {
        host: String::from("box"),
        socket_dir: socket_dir.clone(),
        socket_path: socket_dir.join("ctl"),
    });
    assert_eq!(
        ssh.lines(),
        [format!(
            "-S {}/ctl -O exit box | stdin /dev/null | stdout /dev/null | stderr /dev/null",
            socket_dir.display()
        )]
    );
    assert!(!socket_dir.exists(), "the socket's directory is removed");
}

/// #2792: an install inside croft places the prebuilt binary without
/// touching the terminal, which belongs to croft's screen or the remote
/// session: the remote steps and the copy get an empty stdin and their
/// output goes into the install log.
#[cfg(target_os = "linux")]
#[test]
fn an_install_inside_croft_places_the_prebuilt_off_the_terminal() {
    let bin = tempfile::tempdir().unwrap();
    let ssh_runs = crate::proc::record_runs(bin.path(), "ssh");
    let rsync_runs = crate::proc::record_runs(bin.path(), "rsync");
    let binary = bin.path().join("croft");
    std::fs::write(&binary, "binary").unwrap();
    let ssh = SshControl {
        host: String::from("box"),
        socket_dir: bin.path().to_path_buf(),
        socket_path: bin.path().join("ctl"),
    };
    let lane = crate::remote::bulk::BulkLane::new(crate::remote::bulk::LaneMode::SharedMux, 0);
    // Each stand-in also says it ran: that line must reach the install log,
    // not croft's terminal.
    for name in ["ssh", "rsync"] {
        let recorder = std::fs::read_to_string(bin.path().join(name)).unwrap();
        let body: String = recorder.lines().skip(2).map(|l| format!("{l}\n")).collect();
        crate::proc::stand_in_script(bin.path(), name, &format!("{body}echo {name} step ran\n"));
    }
    let (tx, rx) = std::sync::mpsc::channel();
    place_prebuilt(
        &ssh,
        &binary,
        "stamp",
        &mut |b| ship_prebuilt_logged(&lane, &ssh, b, &tx),
        &mut |step| run_command_streaming(step, &tx),
    )
    .unwrap();
    let ssh_lines = ssh_runs.lines();
    let rsync_lines = rsync_runs.lines();
    assert_eq!(ssh_lines.len(), 2, "mkdir and activate: {ssh_lines:?}");
    assert_eq!(rsync_lines.len(), 1, "one copy: {rsync_lines:?}");
    for run in ssh_lines.iter().chain(&rsync_lines) {
        assert!(
            run.ends_with("| stdin /dev/null | stdout pipe | stderr pipe"),
            "{run}"
        );
    }
    drop(tx);
    let logged: Vec<String> = rx.iter().collect();
    assert_eq!(
        logged,
        ["ssh step ran", "rsync step ran", "ssh step ran"],
        "each step's output went into the install log"
    );
}

/// #1247, #2560: `ssh_socket_read` reads remote config hashes and file
/// contents, treats failed listings as unknown (`None`), and keeps ssh off
/// the user's stdin/stderr via `-n`.
#[cfg(unix)]
#[test]
fn ssh_socket_read_reads_hashes_and_config_off_the_terminal() {
    let bin = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".config/croft");
    std::fs::create_dir_all(&dir).unwrap();
    let contents = "{\"c\": \"#123456\"}\n";
    std::fs::write(dir.join("triggers.json"), contents).unwrap();
    fake_ssh(bin.path(), home.path());
    let ctl = bin.path().join("ctl");

    let got = read_remote_hashes(ssh_socket_read(
        &ctl,
        "box",
        &crate::config_sync::remote_hash_script(),
    ))
    .expect("the listing reads");
    assert_eq!(
        got.get("triggers.json"),
        Some(&crate::config_sync::content_hash(contents.as_bytes())),
        "{got:?}"
    );

    let copy = read_remote_config(&ctl, "box", "triggers.json").unwrap();
    assert_eq!(String::from_utf8_lossy(&copy), contents);

    // Negative: a failed read is unknown, never "absent everywhere".
    assert_eq!(
        read_remote_hashes(ssh_socket_read(&ctl, "box", "exit 255")),
        None
    );

    // Negative: `-n` keeps stdin empty and stderr stays off the terminal.
    let mut cmd = ssh_socket_read(&ctl, "box", "cat && echo done >&2");
    assert!(cmd.get_args().any(|a| a == "-n"));
    let out = crate::proc::spawn_retrying_busy(&mut cmd)
        .and_then(std::process::Child::wait_with_output)
        .unwrap();
    assert!(out.stdout.is_empty());
    assert!(out.stderr.is_empty(), "stderr stays off the terminal");
}

/// #2560: an ssh that is "Text file busy" for a moment (just installed or
/// updated, or a test's stand-in written while another test forked) still
/// gives the remote's copy, as the hash read already did.
#[cfg(unix)]
#[test]
fn a_briefly_busy_ssh_still_reads_the_remote_copy() {
    let bin = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".config/croft");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("triggers.json"), "remote copy\n").unwrap();
    busy_fake_ssh(
        bin.path(),
        home.path(),
        std::time::Duration::from_millis(100),
    );
    let got = read_remote_config(&bin.path().join("ctl"), "box", "triggers.json").unwrap();
    assert_eq!(String::from_utf8_lossy(&got), "remote copy\n");
}

/// #831: either `croft session-host --probe` or `dtach` marks the remote
/// session persistent, matching the launch command's probes.
#[cfg(unix)]
#[test]
fn a_session_host_or_dtach_on_the_remote_makes_the_session_persistent() {
    use std::os::unix::fs::PermissionsExt;
    let exe = |path: &Path, body: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let check = |home: &Path, extra_path: &Path| {
        Command::new("/bin/sh")
            .arg("-c")
            .arg(session_supervisor_check_command())
            .env("HOME", home)
            .env("PATH", format!("{}:/usr/bin:/bin", extra_path.display()))
            .status()
            .unwrap()
            .success()
    };
    let home = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    assert!(!check(home.path(), bin.path()), "neither supervisor");

    let croft = home.path().join(".cargo/bin/croft");
    exe(&croft, "[ \"$1 $2\" = 'session-host --probe' ]");
    assert!(check(home.path(), bin.path()), "croft's session host");

    // A croft too old for session-host, with dtach beside it.
    exe(&croft, "exit 2");
    assert!(!check(home.path(), bin.path()));
    exe(&bin.path().join("dtach"), "exit 0");
    assert!(check(home.path(), bin.path()), "dtach");

    // The check probes exactly as the launched session does.
    let launch = remote_croft_command_for_terminal(None, None, None, None, false, &[], false);
    assert!(launch.contains("croft session-host --probe >/dev/null 2>&1"));
    assert!(launch.contains("command -v dtach >/dev/null 2>&1"));
}

/// `remote_workspace_path` accepts fresh remote reports and matching-host
/// unchanged reports (including case-insensitive FQDNs) while rejecting
/// other hosts, prefix collisions, localhost, and hostless/absent reports.
#[test]
fn remote_workspace_path_resolves_only_matching_remote_reports() {
    let cases = [
        (
            "new remote report after local",
            Some(report("/Users/me/code", Some("localhost"))),
            Some(report("/srv/app", Some("db-1.internal"))),
            Some("/srv/app"),
        ),
        (
            "new remote report with no prior report",
            None,
            Some(report("/srv/app", Some("db-1.internal"))),
            Some("/srv/app"),
        ),
        (
            "unchanged report naming the target host",
            Some(report("/srv/app", Some("db-1"))),
            Some(report("/srv/app", Some("db-1"))),
            Some("/srv/app"),
        ),
        (
            "unchanged domain-qualified report, any case",
            Some(report("/srv/app", Some("DB-1.internal"))),
            Some(report("/srv/app", Some("DB-1.internal"))),
            Some("/srv/app"),
        ),
        (
            "stale report from another host",
            Some(report("/home/old", Some("web-7"))),
            Some(report("/home/old", Some("web-7"))),
            None,
        ),
        (
            "prefix collision db-10 is not db-1",
            Some(report("/x", Some("db-10"))),
            Some(report("/x", Some("db-10"))),
            None,
        ),
        (
            "localhost report is never remote",
            None,
            Some(report("/Users/me", Some("localhost"))),
            None,
        ),
        (
            "hostless report is never remote",
            None,
            Some(report("/Users/me", None)),
            None,
        ),
        ("no report at all", None, None, None),
    ];
    for (label, before, now, expected) in cases {
        assert_eq!(
            remote_workspace_path("db-1", before.as_ref(), now.as_ref()).as_deref(),
            expected,
            "{label}"
        );
    }
}

/// #364: `ssh_destination` parses every `ssh(1)` flag shape, refuses
/// long-option tools (`mosh`, `et`) that would misparse, and ignores
/// non-ssh or incomplete command lines.
#[test]
fn ssh_destination_parses_ssh_argv_and_rejects_other_commands() {
    let valid: &[(&[&str], &str)] = &[
        (&["ssh", "box"], "box"),
        (&["ssh", "user@box"], "user@box"),
        (&["ssh", "-p", "2222", "box"], "box"),
        (&["ssh", "-i", "~/.ssh/id", "box"], "box"),
        (&["ssh", "-o", "StrictHostKeyChecking=no", "box"], "box"),
        (&["ssh", "-4qt", "box"], "box"),
        (&["ssh", "-p2222", "box"], "box"),
        (&["ssh", "box", "tail", "-f", "log"], "box"),
        (&["ssh", "--", "box"], "box"),
        (&["ssh", "-4", "--", "box"], "box"),
        (&["/usr/bin/ssh", "box"], "box"),
        (&["ssh", "--", "-4"], "-4"),
    ];
    for &(cmd, expected) in valid {
        assert_eq!(ssh_destination(cmd).as_deref(), Some(expected), "{cmd:?}");
    }

    // Every arg-taking flag in ssh(1)'s synopsis consumes its value rather
    // than letting the value look like the host (`-P` was missed once).
    for f in [
        "B", "b", "c", "D", "E", "e", "F", "I", "i", "J", "L", "l", "m", "O", "o", "P", "p", "Q",
        "R", "S", "W", "w",
    ] {
        let flag = format!("-{f}");
        assert_eq!(
            ssh_destination(&["ssh", &flag, "decoy", "box"]).as_deref(),
            Some("box"),
            "-{f} swallowed its argument's place"
        );
    }

    let rejected: &[&[&str]] = &[
        // Long-option tools are refused rather than misparsed by ssh's grammar.
        &["mosh", "box"],
        &["mosh", "--port", "60000", "box"],
        &["mosh", "--ssh", "ssh -p 2222", "box"],
        &["et", "box"],
        &["et", "--port", "2022", "box"],
        // Non-ssh or incomplete invocations.
        &["zsh"],
        &["ssh"],
        &["ssh", "-p", "2222"],
        &["ssh-agent"],
        &["ssh-keygen", "-t", "ed25519"],
        &["sshfs", "box:/srv", "/mnt"],
        &["git", "push", "ssh://box/repo"],
        &[],
    ];
    for &cmd in rejected {
        assert_eq!(ssh_destination(cmd), None, "must not match: {cmd:?}");
    }
}

/// #364: destination resolution and `ssh_reroot_decision` match aliases
/// (case-insensitively, ignoring `user@`, preferring an alias over an
/// earlier entry's `HostName`), fall back to `HostName`, and return
/// actionable errors for unknown hosts vs non-SSH panes.
#[test]
fn ssh_reroot_decision_resolves_known_hosts_and_explains_rejections() {
    let targets = parse_ssh_config(
        "Host db-1\n  HostName 10.0.0.4\n  User deploy\n\nHost web\n  HostName web.example\n",
    );
    let resolve = |dest: &str| resolve_offer_host(dest, &targets).map(|t| t.alias.clone());
    for (dest, expected) in [
        ("db-1", Some("db-1")),
        ("deploy@db-1", Some("db-1")),
        ("root@db-1", Some("db-1")),
        ("10.0.0.4", Some("db-1")),
        ("web.example", Some("web")),
        ("DB-1", Some("db-1")),
        ("some-random-box", None),
        ("", None),
        ("db-1:22", None),
    ] {
        assert_eq!(resolve(dest).as_deref(), expected, "dest={dest:?}");
    }

    // An entry's own alias beats an earlier entry's HostName; HostName
    // fallback still works when no alias matches.
    let shadowed =
        parse_ssh_config("Host jump\n  HostName db-1\n\nHost db-1\n  HostName 10.0.0.4\n");
    assert_eq!(
        resolve_offer_host("db-1", &shadowed).map(|t| t.alias.as_str()),
        Some("db-1"),
        "an alias must beat another entry's HostName"
    );
    assert_eq!(
        resolve_offer_host("10.0.0.4", &shadowed).map(|t| t.alias.as_str()),
        Some("db-1")
    );

    let decide = |argv: &[&str]| ssh_reroot_decision(argv, &targets).map(|t| t.alias.clone());
    assert_eq!(decide(&["ssh", "db-1"]), Ok(String::from("db-1")));
    assert_eq!(
        decide(&["ssh", "-p", "2222", "deploy@10.0.0.4"]),
        Ok(String::from("db-1"))
    );

    let unknown = decide(&["ssh", "other-box"]).unwrap_err();
    assert!(
        unknown.contains("other-box") && unknown.contains("ssh/config"),
        "unhelpful: {unknown}"
    );
    for non_ssh in [
        &["zsh"][..],
        &["ssh"][..],
        &["sshfs", "db-1:/srv", "/mnt"][..],
    ] {
        let err = decide(non_ssh).unwrap_err();
        assert_eq!(err, "This pane is not an SSH session", "{non_ssh:?}");
        assert!(!err.contains("ssh/config"));
    }
}

/// `parse_ssh_config` keeps explicit host aliases and ignores wildcards and
/// negated patterns.
#[test]
fn parse_ssh_config_extracts_explicit_hosts() {
    let targets = parse_ssh_config(
        r#"
Host *
  User nobody

Host genesis-cloud github.com
  HostName 10.0.0.2
  User ubuntu

Host !blocked *.internal
  User root
"#,
    );
    assert_eq!(
        targets,
        [
            RemoteTarget {
                alias: String::from("genesis-cloud"),
                host_name: Some(String::from("10.0.0.2")),
                user: Some(String::from("ubuntu")),
            },
            RemoteTarget {
                alias: String::from("github.com"),
                host_name: Some(String::from("10.0.0.2")),
                user: Some(String::from("ubuntu")),
            },
        ]
    );
}

/// `SshControl` puts the host before the remote script, passes `-n` only for
/// background commands, creates a fresh `0o700` control dir with short `ctl`
/// socket paths, and quotes `-e` paths containing spaces or single quotes.
#[test]
fn ssh_control_command_socket_and_quoting() {
    use std::os::unix::fs::PermissionsExt;

    let ssh = SshControl {
        host: String::from("somebox"),
        socket_dir: PathBuf::from("/tmp/x"),
        socket_path: PathBuf::from("/tmp/x/ctl"),
    };
    let args = args_of(&ssh.background_shell("mkdir -p ~/.config/croft"));
    let host_at = args.iter().position(|a| a == "somebox");
    let script_at = args.iter().position(|a| a == "mkdir -p ~/.config/croft");
    assert!(
        host_at.is_some() && script_at.is_some() && host_at < script_at,
        "ssh takes the destination BEFORE the command: {args:?}"
    );
    assert!(
        args.iter().any(|a| a == "-n"),
        "a background command must not inherit stdin: {args:?}"
    );

    let socket = PathBuf::from("/tmp/croft-ctl/ctl");
    assert!(
        args_of(&ssh_socket_command(&socket, true))
            .iter()
            .any(|a| a == "-n"),
        "background ssh must pass -n so it never steals keystrokes"
    );
    assert!(
        !args_of(&ssh_socket_command(&socket, false))
            .iter()
            .any(|a| a == "-n"),
        "interactive ssh must keep the tty"
    );

    let test_dir = std::env::temp_dir().join("croft-ssh-test");
    let sock_path = ssh_control_socket_path_for_test(&test_dir);
    assert!(sock_path.starts_with(&test_dir));
    assert_eq!(sock_path.file_name().and_then(|s| s.to_str()), Some("ctl"));

    let dir = ssh_control_dir().unwrap();
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    assert!(std::fs::DirBuilder::new().create(&dir).is_err());
    std::fs::remove_dir(&dir).unwrap();

    for (path, expected) in [
        ("/tmp/croft-ssh-1234/ctl", "/tmp/croft-ssh-1234/ctl"),
        ("/Users/v a/croft/ctl", "'/Users/v a/croft/ctl'"),
        ("/tmp/it's/ctl", "'/tmp/it'\\''s/ctl'"),
    ] {
        assert_eq!(shell_quote_for_e_arg(Path::new(path)), expected, "{path}");
    }
}

/// Both the rsync source sync and the tar fallback ship only the build-input
/// allow-list, withholding `target*`, `.git`, nested `.DS_Store`, nested
/// `target`, and absent optional members like `build.rs`.
#[test]
fn source_sync_rsync_and_tar_ship_only_build_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("checkout");
    let dst = tmp.path().join("staged");
    for dir in [
        "src",
        "crates/croft-software-core/src",
        "vendor/async-lsp/src",
        "target.noindex/debug",
        "target/debug",
        ".git",
        "src/vendor/target",
    ] {
        std::fs::create_dir_all(src.join(dir)).unwrap();
    }
    std::fs::write(src.join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(src.join("crates/croft-software-core/src/lib.rs"), "//").unwrap();
    std::fs::write(src.join("Cargo.toml"), "[package]").unwrap();
    std::fs::write(src.join("Cargo.lock"), "lock").unwrap();
    std::fs::write(src.join("rust-toolchain.toml"), "[toolchain]").unwrap();
    std::fs::write(src.join("vendor/async-lsp/src/lib.rs"), "//").unwrap();
    std::fs::write(src.join("target.noindex/debug/croft"), "HUGE").unwrap();
    std::fs::write(src.join("target/debug/croft"), "HUGE").unwrap();
    std::fs::write(src.join(".git/config"), "gitdir").unwrap();
    std::fs::write(src.join("crates/.DS_Store"), "finder").unwrap();
    std::fs::write(src.join("src/vendor/target/blob"), "HUGE").unwrap();

    // Check tar members before creating build.rs so absent inputs are omitted.
    let members = source_sync_tar_members(&src);
    assert!(members.contains(&"src"), "src is a build input");
    assert!(members.contains(&"crates"), "crates is a build input");
    assert!(
        members.contains(&"Cargo.toml"),
        "Cargo.toml is a build input"
    );
    assert!(
        !members.iter().any(|m| m.starts_with("target")),
        "the artifact tree must never be packed"
    );
    assert!(
        !members.contains(&"build.rs"),
        "a member that does not exist must not be named, or tar fails"
    );

    std::fs::write(src.join("build.rs"), "fn main() {}").unwrap();
    let mut rsync = Command::new("rsync");
    rsync.arg("-a").args(source_sync_filter_args());
    rsync
        .arg(format!("{}/", src.display()))
        .arg(format!("{}/", dst.display()));
    let Ok(status) = rsync.status() else {
        return; // no rsync on this box; the remote path is unusable anyway
    };
    assert!(status.success(), "rsync exited with {status}");

    for shipped in [
        "src/main.rs",
        "crates/croft-software-core/src/lib.rs",
        "Cargo.toml",
        "Cargo.lock",
        "build.rs",
        "rust-toolchain.toml",
        "vendor/async-lsp/src/lib.rs",
    ] {
        assert!(dst.join(shipped).exists(), "{shipped} must be shipped");
    }
    for withheld in [
        "target.noindex",
        "target",
        ".git",
        "crates/.DS_Store",
        "src/vendor/target",
    ] {
        assert!(
            !dst.join(withheld).exists(),
            "{withheld} must never be shipped: this is the 176 GB bug"
        );
    }
}

/// Remote source dir prep evicts stale dotfiles, build artifacts, and
/// removed inputs while preserving `target/` and current inputs — including
/// on a fresh home and when `~/.cache/croft/source` is a symlink.
#[test]
fn remote_dir_prep_evicts_stale_entries_including_through_symlinks() {
    let checkout = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(checkout.path().join("src")).unwrap();
    std::fs::write(checkout.path().join("Cargo.toml"), "[package]\n").unwrap();
    // No build.rs in this checkout: the staged remote copy is stale.
    let prep = remote_source_dir_prep(checkout.path());
    let run_prep = |home: &Path, label: &str| {
        let status = Command::new("sh")
            .arg("-c")
            .arg(&prep)
            .env("HOME", home)
            .status()
            .unwrap();
        assert!(status.success(), "{label}");
    };

    let direct = tempfile::tempdir().unwrap();
    let source = staged_remote_source(direct.path());
    run_prep(direct.path(), "plain sh on direct source dir");
    assert_prep_outcome(&source);

    let empty = tempfile::tempdir().unwrap();
    run_prep(empty.path(), "a first install has no source dir yet");

    let linked = tempfile::tempdir().unwrap();
    let real = tempfile::tempdir().unwrap();
    let real_source = staged_remote_source(real.path());
    std::fs::create_dir_all(linked.path().join(".cache/croft")).unwrap();
    std::os::unix::fs::symlink(
        real.path().join(".cache/croft/source"),
        linked.path().join(".cache/croft/source"),
    )
    .unwrap();
    run_prep(linked.path(), "plain sh following symlinked source dir");
    assert_prep_outcome(&real_source);
}

/// Release binaries stamp by version when no source tree exists, source
/// stamps hash build inputs only (ignoring `target.noindex` and `docs`),
/// and cargo snapshot directories are distinguished from working repos.
#[test]
fn source_stamps_and_snapshot_detection() {
    let tmp = tempfile::tempdir().unwrap();
    let gone = tmp.path().join("home/runner/work/croft/croft");
    assert_eq!(build_stamp_for(&gone, "0.1.9").unwrap(), "release-v0.1.9");
    assert_ne!(
        build_stamp_for(&gone, "0.1.9").unwrap(),
        build_stamp_for(&gone, "0.1.10").unwrap(),
        "a new release is a new stamp, so the remote updates"
    );

    let root = tmp.path().to_path_buf();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("target.noindex")).unwrap();
    std::fs::create_dir_all(root.join("docs")).unwrap();
    std::fs::write(root.join("Cargo.toml"), "[package]").unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
    std::fs::write(root.join("target.noindex/dep.rlib"), "artifact-v1").unwrap();
    std::fs::write(root.join("docs/NOTES.md"), "notes-v1").unwrap();

    let base = source_stamp_for(&root).unwrap();
    assert_eq!(
        build_stamp_for(&root, "0.1.9").unwrap(),
        base,
        "a source tree is still hashed"
    );

    std::fs::write(root.join("target.noindex/dep.rlib"), "artifact-v2").unwrap();
    std::fs::write(root.join("docs/NOTES.md"), "notes-v2").unwrap();
    assert_eq!(
        source_stamp_for(&root).unwrap(),
        base,
        "build artifacts and docs must not change the source stamp"
    );

    std::fs::write(root.join("src/main.rs"), "fn main() { changed(); }").unwrap();
    assert_ne!(
        source_stamp_for(&root).unwrap(),
        base,
        "a source edit must change the stamp"
    );

    for (path, is_snap) in [
        (
            "/Users/u/.cargo/registry/src/index.crates.io-6f17d22bba15001f/croft-software-0.1.757",
            true,
        ),
        ("/home/u/.cargo/git/checkouts/croft-9a1f/de1a7ab", true),
        (
            "/custom/cargo-home/.cargo/git/checkouts/croft-9a1f/de1a7ab",
            true,
        ),
        (
            "/custom/cargo-home/registry/src/index.crates.io-6f17d22bba15001f/croft-software-0.1.757",
            true,
        ),
        ("/custom/cargo-home/git/checkouts/croft-9a1f/de1a7ab", true),
        ("/Users/u/Documents/croft", false),
        ("/home/u/work/croft", false),
    ] {
        assert_eq!(source_dir_is_snapshot(path), is_snap, "{path}");
    }
    assert!(
        source_snapshot_warning().is_none(),
        "the test build itself must come from a working tree, not a snapshot"
    );
}

/// A rustup target belongs to ONE toolchain. Bumping `rust-toolchain.toml`
/// therefore orphans every cross target, and `croft <host>` degrades from
/// "ship a 34 MB prebuilt binary" to "compile the whole crate graph on the
/// user's VPS" with nothing but a line in `~/.cache/croft/install.log` to
/// say so. That is exactly what the 1.95.0 -> 1.97.1 bump did, unnoticed
/// for four days. This test is the thing that notices.
#[test]
fn the_pinned_toolchain_has_every_cross_target() {
    if let Some(reason) = cross_compile_unavailable_reason() {
        eprintln!("SKIP the_pinned_toolchain_has_every_cross_target: {reason}");
        return;
    }
    let Ok(out) = cross_tool_command_in_checkout("rustup")
        .args(["target", "list", "--installed"])
        .output()
    else {
        eprintln!("SKIP the_pinned_toolchain_has_every_cross_target: rustup would not run");
        return;
    };
    if !out.status.success() {
        eprintln!("SKIP the_pinned_toolchain_has_every_cross_target: rustup errored");
        return;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let installed: Vec<&str> = text.lines().map(str::trim).collect();
    let missing: Vec<&str> = crate::cli::CROSS_TARGETS
        .iter()
        .copied()
        .filter(|t| !installed.contains(t))
        .collect();
    assert!(
        missing.is_empty(),
        "the pinned toolchain is missing {missing:?}, so every remote \
             update will compile croft on the remote box instead of shipping \
             a prebuilt binary. Fix from inside this checkout, so the \
             rust-toolchain.toml override applies:\n    rustup target add {}",
        missing.join(" ")
    );
}

/// Toolchain-sensitive queries run inside the checkout while plain probes do
/// not, GUI launch tool search includes `~/.cargo/bin` and Homebrew paths,
/// and `raise_fd_limit` lifts the soft limit past zig's linker needs.
#[test]
fn cross_tool_discovery_checkout_dir_and_fd_limit() {
    use std::os::unix::fs::PermissionsExt;

    let source = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    assert_eq!(
        cross_tool_command_in_checkout("rustup").get_current_dir(),
        Some(source.as_path()),
        "a target query must resolve the pinned toolchain"
    );
    assert_eq!(
        cross_tool_command("cargo").get_current_dir(),
        None,
        "a presence probe must not trigger a toolchain auto-install"
    );

    let launchd_path = OsString::from("/usr/bin:/bin:/usr/sbin:/sbin");
    let home = PathBuf::from("/Users/example");
    let dirs = cross_tool_search_dirs_from(Some(launchd_path.as_os_str()), Some(home.as_os_str()));
    assert_eq!(dirs.first(), Some(&PathBuf::from("/usr/bin")));
    assert!(dirs.contains(&home.join(".cargo").join("bin")));
    assert!(dirs.contains(&PathBuf::from("/opt/homebrew/bin")));
    assert!(dirs.contains(&PathBuf::from("/usr/local/bin")));

    let tmp = tempfile::tempdir().unwrap();
    let bin_dir = tmp.path().join(".cargo").join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let tool = bin_dir.join("cargo-zigbuild");
    std::fs::write(&tool, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
    let dirs =
        cross_tool_search_dirs_from(Some(launchd_path.as_os_str()), Some(tmp.path().as_os_str()));
    assert_eq!(
        crate::proc::find::first_in("cargo-zigbuild", &dirs),
        Some(tool),
        "the remote fast path must work when Croft.app starts with launchd's stripped PATH"
    );

    let soft = raise_fd_limit();
    assert!(
        soft >= 4096,
        "croft's cross-link opens ~250 rlibs plus zig's own files; a {soft}-fd soft limit reproduces ProcessFdQuotaExceeded"
    );
}

/// `arch_to_musl_triple` maps every supported `uname -m` alias (`x86_64`,
/// `amd64`, `aarch64`, `arm64`) and returns `None` for unsupported arches.
#[test]
fn arch_to_musl_triple_maps_supported_and_rejects_unsupported_arches() {
    for (arch, expected) in [
        ("x86_64", Some("x86_64-unknown-linux-musl")),
        ("amd64", Some("x86_64-unknown-linux-musl")),
        ("aarch64", Some("aarch64-unknown-linux-musl")),
        ("arm64", Some("aarch64-unknown-linux-musl")),
        ("i686", None),
        ("armv7l", None),
        ("ppc64le", None),
        ("riscv64", None),
        ("mips", None),
        ("", None),
    ] {
        assert_eq!(arch_to_musl_triple(arch), expected, "arch={arch:?}");
    }
}

/// Guards against `Cargo.lock` drifting behind `Cargo.toml`, which breaks
/// `--locked` cross-builds and triggers a silent host compile.
#[test]
fn cargo_lock_croft_version_matches_cargo_toml_so_locked_cross_build_never_falls_back() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let toml = std::fs::read_to_string(root.join("Cargo.toml")).unwrap();
    let toml_version = toml
        .lines()
        .find_map(|l| {
            l.strip_prefix("version = \"")
                .and_then(|r| r.strip_suffix('"'))
        })
        .expect("Cargo.toml has a package version");

    let lock = std::fs::read_to_string(root.join("Cargo.lock")).unwrap();
    let mut packages = vec!["croft-software".to_string()];
    let crates_dir = root.join("crates");
    if crates_dir.is_dir() {
        for entry in std::fs::read_dir(&crates_dir).unwrap().flatten() {
            let manifest = entry.path().join("Cargo.toml");
            if !manifest.is_file() {
                continue;
            }
            let text = std::fs::read_to_string(&manifest).unwrap();
            let name = text
                .lines()
                .find_map(|l| {
                    l.strip_prefix("name = \"")
                        .and_then(|r| r.strip_suffix('"'))
                })
                .expect("workspace member has a package name")
                .to_string();
            let version = text
                .lines()
                .find_map(|l| {
                    l.strip_prefix("version = \"")
                        .and_then(|r| r.strip_suffix('"'))
                })
                .expect("workspace member has a package version");
            assert_eq!(
                version,
                toml_version,
                "{} version {version} drifted from root Cargo.toml {toml_version}",
                manifest.display()
            );
            packages.push(name);
        }
    }

    for pkg in packages {
        let needle = format!("name = \"{pkg}\"");
        let lock_version = lock
            .split(&needle)
            .nth(1)
            .and_then(|after| {
                after.lines().find_map(|l| {
                    l.trim()
                        .strip_prefix("version = \"")
                        .and_then(|r| r.strip_suffix('"'))
                })
            })
            .unwrap_or_else(|| panic!("Cargo.lock has a {pkg} entry"));

        assert_eq!(
            lock_version, toml_version,
            "Cargo.lock {pkg} version {lock_version} drifted from Cargo.toml {toml_version}; run `cargo update --workspace --offline`"
        );
    }
}

/// `classify_remote_status` and `is_transport_failure` map exit codes cleanly
/// (only exit 255 triggers auto-reconnect).
#[test]
fn remote_exit_status_classification_and_transport_failure() {
    for (code, class) in [
        (
            Some(DROP_TO_LOCAL_EXIT_CODE),
            RemoteStatusClass::ReturnToLocal,
        ),
        (Some(0), RemoteStatusClass::Exited),
        (Some(127), RemoteStatusClass::NotInstalled),
        (Some(1), RemoteStatusClass::Failed),
        (None, RemoteStatusClass::Failed),
    ] {
        assert_eq!(classify_remote_status(code), class, "code={code:?}");
    }
    for (code, expected) in [
        (Some(255), true),
        (Some(0), false),
        (Some(1), false),
        (Some(101), false),
        (None, false),
    ] {
        assert_eq!(is_transport_failure(code), expected, "code={code:?}");
    }
}

/// #1460: dropping a remote session turns off every mode croft enabled,
/// clears Kitty keyboard flags before leaving the alt screen last, resets
/// host colors, and reattach re-asserts modes and theme colors.
#[test]
fn lost_session_release_resets_every_takeover_mode_screen_and_colors() {
    let release = lost_session_release_seq();
    let takeover = String::from_utf8(crate::app::takeover_mode_seq()).unwrap();
    let mut modes = 0;
    for set in takeover.split("\x1b[?").skip(1) {
        let Some(mode) = set.split('h').next().filter(|m| set.len() > m.len()) else {
            continue;
        };
        for mode in mode.split(';') {
            modes += 1;
            assert!(
                release.contains(&format!("\x1b[?{mode}l")),
                "mode {mode} is left on: {release:?}"
            );
        }
    }
    assert!(
        modes >= 4,
        "the takeover's modes were all read: {takeover:?}"
    );
    assert!(
        release.contains("\x1b[0 q"),
        "the terminal's own cursor shape"
    );
    assert!(release.contains("\x1b[?25h"), "a visible cursor");
    let rest = release.replace("\x1b[?25h", "");
    assert!(
        !rest.contains("h\x1b") && !rest.ends_with('h'),
        "nothing else is turned on: {release:?}"
    );

    let kitty = release.find("\x1b[=0;1u").expect("the kitty flags cleared");
    assert!(release.find("\x1b[<u").is_some_and(|pop| pop < kitty));
    assert!(release.ends_with("\x1b7\x1b[?1049l"), "{release:?}");
    assert!(kitty < release.len() - "\x1b7\x1b[?1049l".len());
    assert!(
        release.contains(crate::host_colors::reset_host_colors_seq()),
        "{release:?}"
    );

    let theme = crate::theme::Theme::BLACK;
    let reattach = String::from_utf8(crate::app::reattach_reassert_seq(theme)).unwrap();
    assert!(reattach.starts_with(&takeover), "{reattach:?}");
    let (r, g, b) = theme.editor_bg_rgb();
    assert!(
        reattach.contains(&format!("\x1b]11;rgb:{r:02x}/{g:02x}/{b:02x}\x07")),
        "the theme's background: {reattach:?}"
    );
    assert!(
        reattach.contains("\x1b]10;rgb:"),
        "and foreground: {reattach:?}"
    );
}

/// #2661: `remote_croft_command_for_terminal` quotes workspace paths,
/// forwards terminal image/OSK/relay/underline-color env hints accurately,
/// honors user overrides, and disables underline colors under dtach.
#[test]
fn remote_croft_command_terminal_env_and_quoting() {
    let quoted = remote_croft_command_for_terminal(
        Some("/tmp/it's here"),
        None,
        None,
        None,
        false,
        &[],
        false,
    );
    assert!(quoted.contains("croft '/tmp/it'\"'\"'s here'"));
    assert!(quoted.starts_with("export CROFT_REMOTE_AUTOUPDATE=1;"));

    for (label, term_prog, term, pane_img, osk, must_have, must_omit) in [
        (
            "iTerm.app forwards inline images",
            Some("iTerm.app"),
            None,
            None,
            false,
            Some("export CROFT_FORCE_INLINE_IMAGES=1 TERM_PROGRAM='iTerm.app';"),
            None,
        ),
        (
            "croft pane image gate blocked",
            Some("croft"),
            None,
            Some("0"),
            false,
            None,
            Some("CROFT_FORCE_INLINE_IMAGES"),
        ),
        (
            "croft pane image gate allowed",
            Some("croft"),
            None,
            Some("1"),
            false,
            Some("export CROFT_FORCE_INLINE_IMAGES=1 TERM_PROGRAM='croft';"),
            None,
        ),
        (
            "ghostty exports kitty hint without OSC-1337",
            Some("ghostty"),
            None,
            None,
            false,
            Some("export TERM_PROGRAM=ghostty;"),
            Some("CROFT_FORCE_INLINE_IMAGES"),
        ),
        (
            "bare kitty detected from TERM",
            None,
            Some("xterm-kitty"),
            None,
            false,
            Some("export TERM_PROGRAM=ghostty;"),
            None,
        ),
        (
            "OSK armed",
            None,
            None,
            None,
            true,
            Some("export CROFT_FORCE_OSK=1;"),
            None,
        ),
        (
            "OSK disarmed",
            None,
            None,
            None,
            false,
            None,
            Some("CROFT_FORCE_OSK"),
        ),
    ] {
        let cmd =
            remote_croft_command_for_terminal(None, term_prog, term, pane_img, osk, &[], false);
        if let Some(needle) = must_have {
            assert!(cmd.contains(needle), "{label}: missing {needle:?} in {cmd}");
        }
        if let Some(needle) = must_omit {
            assert!(
                !cmd.contains(needle),
                "{label}: unexpected {needle:?} in {cmd}"
            );
        }
    }

    let id = relay_session_id("");
    let env = [(String::from("CROFT_RELAY_KEY"), id.clone())];
    let relay_cmd = remote_croft_command_for_terminal(None, None, None, None, false, &env, false);
    assert!(
        relay_cmd.contains(&format!("export CROFT_RELAY_KEY='{id}'")),
        "launch must export the deterministic relay key, got: {relay_cmd}"
    );
    assert!(
        !relay_cmd.contains("CROFT_DROP_RELAY"),
        "launch must not use the old per-connection relay env, got: {relay_cmd}"
    );

    for (supported, value) in [(true, "1"), (false, "0")] {
        let env = with_underline_colors(&[], supported);
        let cmd = remote_croft_command_for_terminal(None, None, None, None, false, &env, false);
        assert!(
            cmd.contains(&format!("export CROFT_UNDERLINE_COLORS='{value}';")),
            "{cmd}"
        );
    }
    let mine = [(String::from("CROFT_UNDERLINE_COLORS"), String::from("1"))];
    let env = with_underline_colors(&mine, false);
    assert_eq!(env.last(), mine.last(), "the user's entry comes last");
    let launch = remote_croft_command_for_terminal(None, None, None, None, false, &[], false);
    assert!(
        launch.contains("export CROFT_SESSION_PERSISTENT=1 CROFT_UNDERLINE_COLORS=0; exec dtach"),
        "{launch}"
    );
}

/// Shared launches prefer `croft session-host`, fall back to `dtach` and
/// direct exec, omit `--workspace` when absent, and solo launches wire
/// `collab-relay` instead of the shared mux.
#[test]
fn remote_croft_command_session_supervisors_and_solo_collab() {
    let shared = remote_croft_command_for_terminal(
        Some("/srv/app"),
        Some("iTerm.app"),
        Some("xterm-256color"),
        None,
        false,
        &[],
        false,
    );
    for needle in [
        "if croft session-host --probe",
        "exec croft session-host --socket",
        ".mux.sock",
        "--workspace '/srv/app' -- croft '/srv/app'",
        "elif command -v dtach",
        "dtach -A",
        "-E",
        "-z",
        "-r winch",
        "export CROFT_SESSION_PERSISTENT=1;",
        "else exec croft",
    ] {
        assert!(shared.contains(needle), "missing {needle:?} in {shared}");
    }
    assert!(!shared.contains("CROFT_COLLAB_ROLE"));

    let no_path = remote_croft_command_for_terminal(None, None, None, None, false, &[], false);
    assert!(no_path.contains("exec croft session-host --socket"));
    assert!(!no_path.contains("--workspace"));
    assert!(no_path.contains(" -- croft;"));

    let solo = remote_croft_command_for_terminal(
        Some("/srv/app"),
        Some("iTerm.app"),
        Some("xterm-256color"),
        None,
        false,
        &[],
        true,
    );
    assert!(!solo.contains("session-host --socket"));
    assert!(!solo.contains("dtach -A"));
    for needle in [
        "if croft collab-relay --probe",
        "collab-relay --ensure --socket",
        &collab_socket_path(Some("/srv/app")),
        "export CROFT_COLLAB_SOCKET=",
        "export CROFT_COLLAB_ROLE=guest;",
        "exec croft '/srv/app'",
    ] {
        assert!(solo.contains(needle), "missing {needle:?} in {solo}");
    }
}

/// Relay session IDs and dtach/mux/collab socket paths are deterministic,
/// share workspace keying, differ across workspaces, and never collide.
#[test]
fn session_and_relay_socket_ids_are_deterministic_and_distinct() {
    assert_eq!(relay_session_id(""), relay_session_id(""));
    assert_ne!(relay_session_id("/srv/app"), relay_session_id("/srv/other"));
    assert!(dtach_socket_path(None).contains(&relay_session_id("")));

    let a1 = dtach_socket_path(Some("/srv/app"));
    let a2 = dtach_socket_path(Some("/srv/app"));
    let b = dtach_socket_path(Some("/srv/other"));
    assert_eq!(a1, a2, "same workspace must map to the same dtach session");
    assert_ne!(a1, b, "different workspaces must not share a session");
    assert!(a1.contains("/.cache/croft/sessions/"));
    assert!(a1.contains(&relay_session_id("/srv/app")));

    let m = mux_socket_path(Some("/srv/app"));
    assert_ne!(m, a1);
    assert!(m.ends_with(".mux.sock"));
    assert!(m.contains(&relay_session_id("/srv/app")));

    let c = collab_socket_path(Some("/srv/app"));
    assert_ne!(c, a1);
    assert_ne!(c, m);
    assert!(c.ends_with(".collab.sock"));
    assert!(c.contains(&relay_session_id("/srv/app")));
}

/// `ship_file_rsync_command` routes over a dedicated bulk lane or throttled
/// shared mux with `--checksum`, ships config files to `.config/croft/`, and
/// never includes trust-bearing `config.json`.
#[test]
fn ship_file_rsync_respects_bulk_lane_throttling_and_excludes_config_json() {
    let remote_shell = |args: &[String]| -> String {
        args.iter()
            .position(|a| a == "-e")
            .map(|i| args[i + 1].clone())
            .expect("rsync must use an explicit -e remote shell")
    };

    let dedicated = crate::remote::bulk::BulkLane::new(
        crate::remote::bulk::LaneMode::Dedicated {
            socket_path: PathBuf::from("/tmp/bulk/ctl"),
        },
        512,
    );
    let bin_args = args_of(&ship_file_rsync_command(
        &dedicated,
        Path::new("/tmp/interactive/ctl"),
        Path::new("/tmp/target/croft"),
        "host:.cargo/bin/croft.new",
    ));
    let bin_e = remote_shell(&bin_args);
    assert!(bin_e.contains("/tmp/bulk/ctl"));
    assert!(!bin_e.contains("/tmp/interactive/ctl"));
    assert!(bin_args.iter().any(|a| a == "--bwlimit=512"));

    let cfg_args = args_of(&ship_file_rsync_command(
        &dedicated,
        Path::new("/tmp/interactive/ctl"),
        Path::new("/home/u/.config/croft/keybindings.json"),
        &crate::config_sync::remote_dest("host", "keybindings.json"),
    ));
    let cfg_e = remote_shell(&cfg_args);
    assert!(cfg_e.contains("/tmp/bulk/ctl") && !cfg_e.contains("/tmp/interactive/ctl"));
    assert!(cfg_args.iter().any(|a| a == "--bwlimit=512"));
    assert!(cfg_args.iter().any(|a| a == "--checksum"));
    assert!(
        cfg_args
            .iter()
            .any(|a| a == "host:.config/croft/keybindings.json"),
        "the file must land in the remote's config dir, got {cfg_args:?}"
    );

    let shared = crate::remote::bulk::BulkLane::new(crate::remote::bulk::LaneMode::SharedMux, 300);
    let shared_args = args_of(&ship_file_rsync_command(
        &shared,
        Path::new("/tmp/interactive/ctl"),
        Path::new("/tmp/target/croft"),
        "host:.cargo/bin/croft.new",
    ));
    assert!(remote_shell(&shared_args).contains("/tmp/interactive/ctl"));
    assert!(shared_args.iter().any(|a| a == "--bwlimit=300"));
    assert!(shared_args.iter().any(|a| a == "--checksum"));

    for s in crate::config_sync::SYNCABLE {
        let args = args_of(&ship_file_rsync_command(
            &shared,
            Path::new("/tmp/ctl"),
            Path::new("/home/u/.config/croft").join(s.name).as_path(),
            &crate::config_sync::remote_dest("host", s.name),
        ));
        assert!(
            !args.iter().any(|a| a.ends_with("config.json")),
            "config.json carries MCP consent and must never be in a push argv, got {args:?}"
        );
    }
}

/// The lane wiring, plus the allow-list that replaced the deny-list.
///
/// The outcome is pinned by `source_sync_rsync_and_tar_ship_only_build_inputs`,
/// which runs rsync for real; this guarantees the allow-list reaches the command.
#[test]
fn source_sync_honors_the_bulk_lane_and_allow_lists_the_build_inputs() {
    let lane = crate::remote::bulk::BulkLane::new(
        crate::remote::bulk::LaneMode::Dedicated {
            socket_path: PathBuf::from("/tmp/bulk/ctl"),
        },
        700,
    );
    let cmd = source_sync_rsync_command(
        &lane,
        Path::new("/tmp/interactive/ctl"),
        OsStr::new("/Users/v/croft/"),
        "host:.cache/croft/source/",
    );
    let args = args_of(&cmd);
    let e = args
        .iter()
        .position(|a| a == "-e")
        .map(|i| args[i + 1].clone())
        .expect("rsync must use an explicit -e remote shell");
    assert!(e.contains("/tmp/bulk/ctl"));
    assert!(!e.contains("/tmp/interactive/ctl"));
    assert!(args.iter().any(|a| a == "--bwlimit=700"));
    for name in SOURCE_STAMP_INPUTS {
        assert!(
            args.iter().any(|a| a == &format!("--include=/{name}")),
            "{name} is a build input and must be shipped"
        );
    }
    assert!(
        args.iter().any(|a| a == "--exclude=*"),
        "the allow-list is only an allow-list if everything else is denied"
    );
    for name in SOURCE_SKIP_NAMES {
        assert!(
            args.iter().any(|a| a == &format!("--exclude={name}")),
            "{name} is skipped by the stamp walk, so it must not be shipped"
        );
    }
    assert!(args.iter().any(|a| a == "--delete"));
}

/// `parse_relay_request` parses pull, open, clipboard, copy, IPv4/IPv6
/// forward (defaulting `open` to false), and unforward verbs while rejecting
/// malformed lines and arbitrary target hosts.
#[test]
fn parse_relay_request_handles_all_verbs_and_rejects_malformed_lines() {
    assert!(matches!(
        parse_relay_request("pull\tabc-123\t/Users/v/foo.txt"),
        Some(RelayRequest::Pull { id, src }) if id == "abc-123" && src == "/Users/v/foo.txt"
    ));
    assert!(matches!(
        parse_relay_request("open\topen-1\thttps://example.com/x"),
        Some(RelayRequest::Open { id, url }) if id == "open-1" && url == "https://example.com/x"
    ));
    assert!(matches!(
        parse_relay_request("clipboard\tclip-7"),
        Some(RelayRequest::Clipboard { id }) if id == "clip-7"
    ));
    assert!(matches!(
        parse_relay_request("copy\tcopy-7"),
        Some(RelayRequest::Copy { id }) if id == "copy-7"
    ));
    assert!(matches!(
        parse_relay_request("forward\tfwd-1\t3000\t1"),
        Some(RelayRequest::Forward { id, port, open: true, remote_ipv6: false })
            if id == "fwd-1" && port == "3000"
    ));
    assert!(matches!(
        parse_relay_request("forward\tfwd-2\t8080"),
        Some(RelayRequest::Forward { id, port, open: false, remote_ipv6: false })
            if id == "fwd-2" && port == "8080"
    ));
    assert!(matches!(
        parse_relay_request("forward\tfwd-v6\t8080\t0\t[::1]"),
        Some(RelayRequest::Forward { id, port, open: false, remote_ipv6: true })
            if id == "fwd-v6" && port == "8080"
    ));
    assert!(matches!(
        parse_relay_request("unforward\tunfwd-v6\t51234\t8080\t[::1]"),
        Some(RelayRequest::Unforward { local, remote, remote_ipv6: true })
            if local == "51234" && remote == "8080"
    ));

    for bad in [
        "ping\tabc\t/x",
        "pull\t\t/x",
        "pull\tabc\t",
        "clipboard\t",
        "copy\t",
        "forward\tfwd-3\t",
        "forward\tfwd-bad\t8080\t0\texample.com",
        "unforward\tu-bad\t5000\t8080\texample.com",
    ] {
        assert!(parse_relay_request(bad).is_none(), "must reject {bad:?}");
    }
}

/// Relay safety filters accept only `http`/`https`/`mailto` URLs without
/// control characters and reject copy IDs that could traverse or inject into
/// shell commands.
#[test]
fn relay_url_and_copy_id_safety_validation() {
    for (url, safe) in [
        ("https://example.com/path", true),
        ("http://example.com", true),
        ("HTTPS://Example.COM", true),
        ("mailto:foo@example.com", true),
        ("file:///etc/passwd", false),
        ("javascript:alert(1)", false),
        ("ssh://attacker", false),
        ("https://example.com\nrm -rf /", false),
        ("https://example.com\r\nx", false),
        ("plaintext", false),
    ] {
        assert_eq!(url_is_safe_to_open(url), safe, "url={url:?}");
    }

    for (id, safe) in [
        ("copy-12345-0", true),
        ("../../../../etc/passwd", false),
        ("../outside", false),
        ("copy/7", false),
        ("copy 7", false),
        ("copy;rm -rf /", false),
        ("copy$(id)", false),
        ("", false),
    ] {
        assert_eq!(copy_request_id_is_safe(id), safe, "id={id:?}");
    }
}

/// Relay claims are mutually exclusive, `relay_setup_error` appends stderr
/// only when non-empty, and `pick_local_port` picks a free unprivileged port.
#[cfg(unix)]
#[test]
fn relay_claim_setup_error_and_port_selection() {
    use std::os::unix::process::ExitStatusExt as _;

    let status = ExitStatus::from_raw(256); // exit code 1
    assert_eq!(
        relay_setup_error(status, b"  ssh: connect refused \n"),
        format!("remote relay setup failed with {status}: ssh: connect refused")
    );
    assert_eq!(
        relay_setup_error(status, b" \n"),
        format!("remote relay setup failed with {status}")
    );
    assert!(!relay_setup_error(status, b"").ends_with(": "));

    let tmp = tempfile::tempdir().unwrap();
    let inbox = tmp.path().join("inbox").display().to_string();
    let run = |cmd: String| {
        Command::new("sh")
            .arg("-c")
            .arg(cmd)
            .status()
            .unwrap()
            .success()
    };
    assert!(run(claim_command(&inbox, "open-1-2")));
    assert!(
        !run(claim_command(&inbox, "open-1-2")),
        "a second claim loses"
    );
    assert!(run(claim_command(&inbox, "open-1-3")));
    assert_eq!(
        parse_relay_request("open\topen-1\thttps://x/").and_then(|r| r.id().map(str::to_string)),
        Some(String::from("open-1"))
    );

    let p = pick_local_port(54321);
    assert!(p == 54321 || p >= 1024, "got {p}");
}

/// Pull refuses hidden paths, symlinks into hidden directories, traversal,
/// and relative paths, and excludes dotfiles when archiving a folder (while
/// safely handling leading-dash filenames).
#[test]
fn pull_refuses_hidden_paths_symlinks_and_excludes_dotfiles_from_tar() {
    // Not `tempdir()`: its `.tmpXXXX` name is itself hidden.
    let dir = tempfile::Builder::new()
        .prefix("croft-pull")
        .tempdir()
        .unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let home = root.join("home");
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::create_dir_all(home.join("docs/.git")).unwrap();
    std::fs::write(home.join(".ssh/id_ed25519"), "key").unwrap();
    std::fs::write(home.join("docs/.git/cfg"), "x").unwrap();
    std::fs::write(home.join("docs/a.txt"), "a").unwrap();
    std::fs::write(home.join("-dash"), "d").unwrap();
    std::os::unix::fs::symlink(home.join(".ssh/id_ed25519"), home.join("key")).unwrap();

    assert!(pull_source_allowed(&home.join("-dash")));
    assert!(!pull_source_allowed(&home.join(".ssh/id_ed25519")));
    assert!(!pull_source_allowed(&home.join("key")), "a link into .ssh");
    assert!(!pull_source_allowed(&home.join("x/../.ssh/id_ed25519")));
    assert!(!pull_source_allowed(Path::new("relative.txt")));

    let list = |parent: &Path, name: &str| {
        let packed = Command::new("tar")
            .args(pull_tar_args(parent, OsStr::new(name)))
            .output()
            .unwrap();
        assert!(
            packed.status.success(),
            "{}",
            String::from_utf8_lossy(&packed.stderr)
        );
        let mut listing = Command::new("tar")
            .args(["-t", "-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Write;
        listing
            .stdin
            .take()
            .unwrap()
            .write_all(&packed.stdout)
            .unwrap();
        String::from_utf8(listing.wait_with_output().unwrap().stdout).unwrap()
    };
    let names = list(&root, "home");
    assert!(
        names.contains("home/docs/a.txt") && names.contains("home/-dash"),
        "{names}"
    );
    assert!(
        !names.contains(".ssh") && !names.contains(".git"),
        "{names}"
    );
    assert_eq!(list(&home, "-dash").trim(), "-dash");
}

/// Relay copy drops payloads past `MAX_COPY_PAYLOAD_BYTES` and copies valid
/// payloads onto the local clipboard, removing the remote inbox file either way.
#[cfg(unix)]
#[test]
fn relay_copy_transfers_within_cap_and_drops_oversized_payloads() {
    let bin = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    fake_ssh(bin.path(), home.path());
    let inbox = home.path().join("inbox");
    std::fs::create_dir(&inbox).unwrap();
    let ctl = bin.path().join("ctl");
    let inbox_str = inbox.to_str().unwrap();

    // Run the oversized check first while this thread's mock clipboard is empty.
    let huge = inbox.join("copy-1-2.txt");
    std::fs::write(&huge, "x".repeat(MAX_COPY_PAYLOAD_BYTES + 1)).unwrap();
    handle_copy_request("box", &ctl, inbox_str, "copy-1-2");
    assert_eq!(crate::clipboard::read_string(), None);
    assert!(!huge.exists(), "oversized payload file is still removed");

    let small = inbox.join("copy-1-1.txt");
    std::fs::write(&small, "copied text").unwrap();
    handle_copy_request("box", &ctl, inbox_str, "copy-1-1");
    assert_eq!(
        crate::clipboard::read_string().as_deref(),
        Some("copied text")
    );
    assert!(!small.exists(), "the payload's file is removed");
}

/// #2795: a `tar` that emits more stderr warnings than a pipe buffer holds
/// neither hangs on success nor drops its `.err` failure report on exit 2.
#[cfg(unix)]
#[test]
fn pull_handles_pipe_filling_tar_warnings_on_success_and_failure() {
    let run_case = |tar_body: &'static str, record_stdin: bool| -> (String, String) {
        let dir = tempfile::Builder::new()
            .prefix("croft-pull")
            .tempdir()
            .unwrap();
        let src = dir.path().join("notes.txt");
        std::fs::write(&src, "hello").unwrap();
        let bin = tempfile::Builder::new()
            .prefix("croft-bin")
            .tempdir()
            .unwrap();
        let bin_path = bin.path().to_path_buf();
        let calls = bin.path().join("ssh-args");
        let fed = bin.path().join("ssh-stdin");
        let src = src.display().to_string();
        let (tx, rx) = std::sync::mpsc::channel();
        let (calls_for_ssh, fed_for_ssh) = (calls.clone(), fed.clone());
        std::thread::spawn(move || {
            crate::proc::stand_in_script(&bin_path, "tar", tar_body);
            let stdin_sink = if record_stdin {
                format!("cat >> '{}'", fed_for_ssh.display())
            } else {
                String::from("cat >/dev/null")
            };
            crate::proc::stand_in_script(
                &bin_path,
                "ssh",
                &format!(
                    "echo \"$*\" >> '{}'\n{stdin_sink}\n",
                    calls_for_ssh.display()
                ),
            );
            handle_pull_request(
                "host",
                Path::new("/nonexistent/ctl"),
                "/tmp/inbox",
                "req1",
                &src,
            );
            let _ = tx.send(());
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_secs(20)).is_ok(),
            "the pull hung on tar's warnings"
        );
        (
            std::fs::read_to_string(&calls).unwrap_or_default(),
            std::fs::read_to_string(&fed).unwrap_or_default(),
        )
    };

    let (ok_calls, _) = run_case("head -c 1048576 /dev/zero >&2\necho archive\n", false);
    assert!(
        ok_calls.contains("tar -x"),
        "the archive was sent: {ok_calls}"
    );

    let (err_calls, err_fed) = run_case(
        "yes 'tar: notes.txt: Cannot open: Permission denied' | head -c 524288 >&2\n\
         echo 'tar: Exiting with failure status due to previous errors' >&2\n\
         exit 2\n",
        true,
    );
    assert!(
        err_calls.contains("/tmp/inbox/req1/.err"),
        "the failure was written back: {}",
        err_calls
            .lines()
            .map(|l| &l[..l.len().min(200)])
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert!(
        err_fed.contains("tar: Exiting with failure status due to previous errors"),
        "the failure says why: {} bytes fed",
        err_fed.len()
    );
}

/// #262 review: a read of the settings that skipped a broken layer keeps
/// the last clean exclusions rather than falling back to none, which
/// would push to a host the user excluded.
#[test]
fn a_broken_config_read_keeps_the_last_good_sync_exclusions() {
    let mut ex = SyncExclusions { known: None };
    let broken = crate::config_layers::MergedConfig {
        prefs: crate::prefs::Prefs::default(),
        provenance: Default::default(),
        chain: Vec::new(),
        warnings: vec![String::from("config.json: expected value at line 1")],
        user_config_error: Some(String::from("config.json: expected value at line 1")),
    };
    ex.update(broken.clone());
    assert_eq!(ex.known, None);

    let prefs = crate::prefs::Prefs {
        config_sync_excluded_hosts: vec![String::from("shared-box")],
        config_sync_excluded_files: vec![String::from("macros.json")],
        ..Default::default()
    };
    let clean = crate::config_layers::MergedConfig {
        prefs,
        provenance: Default::default(),
        chain: Vec::new(),
        warnings: Vec::new(),
        user_config_error: None,
    };
    ex.update(clean);
    let good = Some((
        vec![String::from("shared-box")],
        vec![String::from("macros.json")],
    ));
    assert_eq!(ex.known, good);

    ex.update(broken);
    assert_eq!(ex.known, good);
}

/// #262: live re-push sends each edit once, skips excluded files/hosts,
/// retries failed pushes after `REPUSH_RETRY`, holds edits while exclusions
/// are unknown, and leaves remotely edited files alone without retrying.
#[test]
fn a_live_repush_handles_edits_retries_exclusions_and_holds() {
    use crate::config_sync::ConfigWatch;

    fn run_tick<G: FnMut() -> RepushGate>(
        state: &mut RepushState,
        dir: &Path,
        now: std::time::Instant,
        mut gate: G,
        result: PushResult,
    ) -> (Vec<Vec<&'static str>>, Vec<String>) {
        let mut sent = Vec::new();
        let mut lines = Vec::new();
        repush_tick(
            state,
            dir,
            now,
            &mut gate,
            &mut |files| {
                sent.push(files.iter().map(|(s, _)| s.name).collect());
                result.clone()
            },
            &mut |l| lines.push(l),
        );
        (sent, lines)
    }

    let dir = tempfile::tempdir().unwrap();
    let keys = dir.path().join("keybindings.json");
    let snips = dir.path().join("snippets.json");
    let macros = dir.path().join("macros.json");
    std::fs::write(&keys, "[]").unwrap();
    let mut state = RepushState::new(ConfigWatch::new(vec![
        keys.clone(),
        snips.clone(),
        macros.clone(),
    ]));
    let t0 = std::time::Instant::now();
    let step = ConfigWatch::INTERVAL;

    let (sent, _) = run_tick(
        &mut state,
        dir.path(),
        t0 + step,
        || RepushGate::Push(Vec::new()),
        PushResult::default(),
    );
    assert!(sent.is_empty(), "nothing edited yet");

    std::fs::write(&keys, r#"[{"key": "ctrl+k"}]"#).unwrap();
    std::fs::write(&snips, "{}").unwrap();
    std::fs::write(&macros, "{}").unwrap();
    let failed_at = t0 + step * 2;
    let (sent, lines) = run_tick(
        &mut state,
        dir.path(),
        failed_at,
        || RepushGate::Push(vec![String::from("macros.json")]),
        PushResult {
            failed: vec!["snippets.json"],
            held: Vec::new(),
        },
    );
    assert_eq!(sent, [["keybindings.json", "snippets.json"]]);
    assert_eq!(
        lines,
        [
            "Config sync: re-pushed keybindings.json",
            "Config sync: could not re-push snippets.json (the remote keeps its copy)",
        ]
    );

    let (sent, _) = run_tick(
        &mut state,
        dir.path(),
        t0 + step * 3,
        || RepushGate::Push(Vec::new()),
        PushResult::default(),
    );
    assert!(sent.is_empty(), "no retry before REPUSH_RETRY");

    let retried_at = failed_at + REPUSH_RETRY;
    let (sent, lines) = run_tick(
        &mut state,
        dir.path(),
        retried_at,
        || RepushGate::Push(Vec::new()),
        PushResult::default(),
    );
    assert_eq!(sent, [["snippets.json"]]);
    assert!(state.pending.is_empty());
    assert_eq!(lines, ["Config sync: re-pushed snippets.json"]);

    // Excluded host gets nothing.
    std::fs::write(&keys, "[ ]").unwrap();
    let excluded_at = retried_at + step;
    let (sent, _) = run_tick(
        &mut state,
        dir.path(),
        excluded_at,
        || RepushGate::HostExcluded,
        PushResult::default(),
    );
    assert!(sent.is_empty(), "an excluded host is never pushed to");
    assert!(state.pending.is_empty());

    // Unknown exclusions hold the edit and flush once exclusions read cleanly.
    std::fs::write(&keys, r#"[{"key": "ctrl+j", "x": 1}]"#).unwrap();
    let held_at = excluded_at + step;
    let (sent, lines) = run_tick(
        &mut state,
        dir.path(),
        held_at,
        || RepushGate::Unknown,
        PushResult::default(),
    );
    assert!(
        sent.is_empty(),
        "nothing leaves while exclusions are unknown"
    );
    assert_eq!(state.pending.len(), 1, "the edit is held");
    assert!(lines[0].contains("holding changes"), "{lines:?}");

    let released_at = held_at + REPUSH_RETRY;
    let (sent, _) = run_tick(
        &mut state,
        dir.path(),
        released_at,
        || RepushGate::Push(Vec::new()),
        PushResult::default(),
    );
    assert_eq!(sent, [["keybindings.json"]]);
    assert!(state.pending.is_empty());

    // A file edited on the remote is held, not retried, and logs `--diff`.
    std::fs::write(&keys, r#"[{"key": "ctrl+m"}]"#).unwrap();
    let (_, lines) = run_tick(
        &mut state,
        dir.path(),
        released_at + step,
        || RepushGate::Push(Vec::new()),
        PushResult {
            failed: Vec::new(),
            held: vec!["keybindings.json"],
        },
    );
    assert!(state.pending.is_empty(), "a held file is not retried");
    assert!(state.retry_at.is_none());
    assert!(!lines.iter().any(|l| l.contains("re-pushed")), "{lines:?}");
    assert!(
        lines
            .iter()
            .any(|l| l.contains("left keybindings.json alone") && l.contains("--diff")),
        "{lines:?}"
    );
}

/// #694, #950: the remote install script parses as valid `sh`, leaves rc
/// files alone, never prompts for sudo, ensures the C toolchain, yields to a
/// live croft session, bounds memory, marks itself OOM-first, and documents
/// all side effects.
#[test]
fn remote_install_command_script_invariants() {
    let command = remote_install_command("abc123");

    let out = Command::new("sh")
        .args(["-n", "-c", &command])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    assert!(command.contains("cargo install --path \"$HOME/.cache/croft/source\""));
    assert!(command.contains("printf %s 'abc123' > \"$HOME/.cache/croft/install-stamp\""));
    let rustup = command
        .lines()
        .find(|l| l.contains("sh.rustup.rs"))
        .expect("rustup bootstraps a box without cargo");
    assert!(rustup.contains("--no-modify-path"), "{rustup}");
    assert!(command.contains("sudo -n \"$@\""));
    assert!(
        !command.contains("CROFT_SUDO"),
        "a variable holding `sudo -n` is one word to zsh"
    );
    let said = REMOTE_COMPILE_SIDE_EFFECTS.join(" ");
    for named in [
        "rustup",
        "~/.rustup",
        "~/.cargo",
        "sudo",
        "dtach",
        "curl",
        "ca-certificates",
    ] {
        assert!(said.contains(named), "the prompt names {named}: {said}");
    }

    let install = command.find("cargo install --path").unwrap();
    let before = |needle: &str| {
        let at = command
            .find(needle)
            .unwrap_or_else(|| panic!("missing {needle:?}"));
        assert!(at < install, "{needle:?} must come before the compile");
    };
    assert!(command.contains("build-essential"));
    let ensure_call = command
        .rfind("\ncroft_ensure_build_toolchain")
        .expect("toolchain ensure must be invoked");
    assert!(
        ensure_call < install,
        "the C toolchain must be ensured before `cargo install` runs"
    );
    for needle in [
        "echo 1000 > /proc/self/oom_score_adj",
        "pgrep -x croft",
        "/proc/meminfo",
        "-lt 16777216",
        "systemd-run --user --scope",
        "MemoryMax=",
        "MemorySwapMax=0",
        "CROFT_MARK=\"$HOME/.cache/croft/building.$$\"",
        "trap '",
    ] {
        before(needle);
    }
    assert!(command.contains("CROFT_JOBS=1"));
    assert!(command.contains("ionice") && command.contains("-c3"));
    assert!(
        command.contains(r#"eval "exec $CROFT_MEMCAP $CROFT_NICE $CROFT_IONICE""#),
        "the memory cap must wrap the compile itself"
    );
    let avail = command.find("-lt 2097152").unwrap();
    let avail_branch = &command[avail..command[avail..].find("fi\n").unwrap() + avail];
    assert!(
        avail_branch.contains("CROFT_JOBS=1"),
        "low available memory must drop to one job: {avail_branch}"
    );
    let cleared = command
        .rfind("rm -f \"$CROFT_MARK\" \"$CROFT_MARK.boot\"")
        .unwrap();
    assert!(cleared > install);
}

/// The remote install probe puts `$HOME/.cargo/bin` on `PATH` before
/// checking `croft`, and activation writes the stamp before clearing the
/// updating marker.
#[test]
fn remote_install_check_and_activate_commands() {
    let check = remote_install_check_command();
    let path_pos = check
        .find("export PATH=\"$HOME/.cargo/bin:$PATH\"")
        .unwrap();
    let probe_pos = check.find("command -v croft").unwrap();
    assert!(check.contains(". \"$HOME/.cargo/env\""));
    assert!(path_pos < probe_pos);
    assert!(check.contains("cat \"$HOME/.cache/croft/install-stamp\""));

    let activate = activate_command("deadbeef");
    assert!(activate.contains("mv \"$HOME/.cargo/bin/croft.new\" \"$HOME/.cargo/bin/croft\""));
    let stamp_at = activate
        .find("printf %s 'deadbeef' > \"$HOME/.cache/croft/install-stamp\"")
        .expect("stamp write present");
    let clear_at = activate
        .find("rm -f \"$HOME/.cache/croft/updating\"")
        .expect("marker clear present");
    assert!(
        stamp_at < clear_at,
        "stamp must be written before marker clear"
    );
}

/// `spawn_log_tee` forwards every install log line downstream unchanged and
/// persists it to the local log file.
#[test]
fn install_log_tee_writes_lines_to_file_and_forwards_them_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("install.log");
    let (down_tx, down_rx) = std::sync::mpsc::channel::<String>();
    let tee = spawn_log_tee(path.clone(), down_tx);
    tee.send(String::from("Cross-compiling croft locally"))
        .unwrap();
    tee.send(String::from("Local cross-build skipped (zig missing)"))
        .unwrap();
    let timeout = std::time::Duration::from_secs(2);
    assert_eq!(
        down_rx.recv_timeout(timeout).unwrap(),
        "Cross-compiling croft locally",
        "downstream consumers must still receive every line"
    );
    assert_eq!(
        down_rx.recv_timeout(timeout).unwrap(),
        "Local cross-build skipped (zig missing)"
    );
    drop(tee);
    let deadline = std::time::Instant::now() + timeout;
    let mut contents = String::new();
    while std::time::Instant::now() < deadline {
        contents = std::fs::read_to_string(&path).unwrap_or_default();
        if contents.contains("zig missing") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(contents.contains("Cross-compiling croft locally"));
    assert!(
        contents.contains("Local cross-build skipped (zig missing)"),
        "the skip REASON is the whole point of the persistent log"
    );
}

/// The rendered install script as a `sh` command under a scratch home in
/// `dir`, with stub tools, not yet started.
#[cfg(unix)]
fn install_command(
    dir: &Path,
    cargo_exit: u8,
    systemd_run: &str,
    seen: &Path,
    hold: Option<&Path>,
) -> Command {
    install_command_under("sh", dir, cargo_exit, systemd_run, seen, hold)
}

/// [`install_command`] under a given shell: the script runs under the
/// remote user's login shell, which is often zsh (#734).
#[cfg(unix)]
fn install_command_under(
    shell: &str,
    dir: &Path,
    cargo_exit: u8,
    systemd_run: &str,
    seen: &Path,
    hold: Option<&Path>,
) -> Command {
    use std::os::unix::fs::PermissionsExt;
    let bin = dir.join("bin");
    let home = dir.join("home");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(home.join(".cache/croft")).unwrap();
    let stub = |name: &str, body: &str| {
        let path = bin.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    for ok in ["cc", "pkg-config", "dtach"] {
        stub(ok, "exit 0");
    }
    stub("pgrep", "exit 1");
    stub("systemd-run", systemd_run);
    let tries =
        crate::test_budget::spawn_budget(std::time::Duration::from_secs(5)).as_millis() / 50;
    stub(
        "cargo",
        &format!(
            r#"i=0
while [ "$i" -lt {tries} ]; do
  for f in "$HOME"/.cache/croft/building.*; do
    case "$f" in
      *.boot) ;;
      *) if [ "$(cat "$f" 2>/dev/null)" = "$$" ]; then m=$$; b=$(cat "$f.boot" 2>/dev/null); break 2; fi ;;
    esac
  done
  sleep 0.05; i=$((i+1))
done
printf '%s %s %s' "$$" "$m" "$b" > "$CROFT_TEST_SEEN"
if [ -n "$CROFT_TEST_HOLD" ]; then
  : > "$CROFT_TEST_HOLD.ready"
  j=0
  while [ ! -e "$CROFT_TEST_HOLD" ] && [ "$j" -lt {tries} ]; do sleep 0.05; j=$((j+1)); done
fi
exit {cargo_exit}"#
        ),
    );
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let mut cmd = Command::new(shell);
    cmd.arg("-c")
        .arg(remote_install_command("abc123"))
        .env_clear()
        .env("HOME", &home)
        .env("PATH", path)
        .env("CROFT_TEST_SEEN", seen)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(hold) = hold {
        cmd.env("CROFT_TEST_HOLD", hold);
    }
    cmd
}

/// Run the rendered install script to the end (see [`install_command`])
/// and report whether it succeeded and what the stub `cargo` saw.
#[cfg(unix)]
fn run_install_script(dir: &Path, cargo_exit: u8) -> (bool, String) {
    let seen = dir.join("seen");
    let status = install_command(dir, cargo_exit, "exit 1", &seen, None)
        .status()
        .unwrap();
    let seen = std::fs::read_to_string(seen).unwrap_or_default();
    (status.success(), seen)
}

/// Any `building.*` marker left under the scratch home.
#[cfg(unix)]
fn leftover_markers(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir.join("home/.cache/croft"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("building."))
        .collect()
}

/// Alive and not a zombie: a killed script's cargo is reparented, and
/// reads as alive to `kill -0` until its new parent reaps it.
#[cfg(target_os = "linux")]
fn running(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| s.rsplit_once(") ").map(|(_, rest)| !rest.starts_with('Z')))
        .unwrap_or(false)
}

/// Whether croft would see a live build in the scratch home's cache.
#[cfg(target_os = "linux")]
fn build_seen(dir: &Path) -> bool {
    crate::update_watch::source_build_running(
        &dir.join("home/.cache/croft"),
        crate::update_watch::boot_id,
        crate::update_watch::boot_time,
        running,
    )
}

/// #737: SIGTERM to the script's shell mid-compile leaves cargo running,
/// and the marker keeps naming it: croft still sees the build, and sees
/// it end when cargo does.
#[cfg(target_os = "linux")]
#[test]
fn a_killed_install_shell_leaves_the_marker_naming_the_live_compile() {
    let tmp = tempfile::tempdir().unwrap();
    let hold = tmp.path().join("hold");
    let seen = tmp.path().join("seen");
    let mut shell = install_command(tmp.path(), 0, "exit 1", &seen, Some(&hold))
        .spawn()
        .unwrap();
    let ready = tmp.path().join("hold.ready");
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the stub compile to start",
        || ready.exists(),
    );
    let seen = std::fs::read_to_string(&seen).unwrap();
    let cargo: u32 = seen.split(' ').next().unwrap().parse().unwrap();
    assert!(seen.starts_with(&format!("{cargo} {cargo}")), "{seen}");

    // SAFETY: signals the shell this test spawned, by its own pid.
    unsafe {
        libc::kill(shell.id() as libc::pid_t, libc::SIGTERM);
    }
    let _ = shell.wait();
    assert!(running(cargo), "the compile must outlive its shell");
    assert_eq!(
        leftover_markers(tmp.path())
            .iter()
            .filter(|n| !n.ends_with(".boot"))
            .map(|n| std::fs::read_to_string(tmp.path().join("home/.cache/croft").join(n)).unwrap())
            .collect::<Vec<_>>(),
        [cargo.to_string()],
        "the marker must keep naming the compile"
    );
    assert!(build_seen(tmp.path()), "croft must still see the build");

    std::fs::write(&hold, "").unwrap();
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the build to read as over once the compile exits",
        || !build_seen(tmp.path()),
    );
}

/// #737: two installs at once each keep their own marker, so the one
/// finishing first cannot make the other's build look over.
#[cfg(target_os = "linux")]
#[test]
fn a_second_install_finishing_first_leaves_the_first_ones_marker() {
    let tmp = tempfile::tempdir().unwrap();
    let hold = tmp.path().join("hold");
    let mut long = install_command(
        tmp.path(),
        0,
        "exit 1",
        &tmp.path().join("seen-long"),
        Some(&hold),
    )
    .spawn()
    .unwrap();
    let ready = tmp.path().join("hold.ready");
    crate::test_budget::await_spawned(
        std::time::Duration::from_secs(10),
        "the long build's compile to start",
        || ready.exists(),
    );
    let short = install_command(
        tmp.path(),
        0,
        "exit 1",
        &tmp.path().join("seen-short"),
        None,
    )
    .status()
    .unwrap();
    assert!(short.success());
    assert!(
        build_seen(tmp.path()),
        "the short build's end hid the long one: {:?}",
        leftover_markers(tmp.path())
    );

    std::fs::write(&hold, "").unwrap();
    assert!(long.wait().unwrap().success());
    assert!(leftover_markers(tmp.path()).is_empty());
}

/// #737: the compile runs under the memory cap only when the probe reads
/// the limit back from its test scope; `max` means the controller is not
/// delegated and the limit would be ignored.
#[cfg(target_os = "linux")]
#[test]
fn the_install_script_caps_the_compile_only_when_the_limit_reads_back() {
    for (probe, capped) in [("67108864", true), ("max", false)] {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("capped");
        let systemd_run = format!(
            r#"while [ $# -gt 0 ]; do case "$1" in -p) shift 2 ;; --*) shift ;; *) break ;; esac; done
if [ "$1" = sh ]; then echo {probe}; exit 0; fi
: > "{}"
exec "$@""#,
            log.display()
        );
        let seen = tmp.path().join("seen");
        let status = install_command(tmp.path(), 0, &systemd_run, &seen, None)
            .status()
            .unwrap();
        assert!(status.success(), "probe {probe}");
        assert_eq!(log.exists(), capped, "probe {probe}");
        let seen = std::fs::read_to_string(&seen).unwrap();
        let mut f = seen.split(' ');
        assert_eq!(f.next(), f.next(), "probe {probe}: {seen}");
    }
}

/// #694, #736: the install script marks the compile PID (with boot sidecar),
/// clears its own marker on success or failure, and sweeps only dead,
/// prior-boot, or orphaned markers while keeping live same-boot ones.
#[cfg(unix)]
#[test]
fn install_script_manages_and_sweeps_build_markers() {
    let tmp = tempfile::tempdir().unwrap();
    let (ok, seen) = run_install_script(tmp.path(), 0);
    assert!(ok, "the stubbed install must succeed");
    let mut fields = seen.splitn(3, ' ');
    let (own, marked, boot) = (
        fields.next().unwrap(),
        fields.next().expect("cargo ran and reported"),
        fields.next().unwrap_or_default(),
    );
    let host_boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|b| b.trim().to_string())
        .unwrap_or_default();
    assert_eq!(boot.trim(), host_boot, "the marker's boot sidecar");
    assert_eq!(
        own, marked,
        "while cargo runs the marker must name cargo itself"
    );
    assert!(leftover_markers(tmp.path()).is_empty());
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("home/.cache/croft/install-stamp")).unwrap(),
        "abc123"
    );

    // A failing compile fails the install and still clears its marker.
    let failed = tempfile::tempdir().unwrap();
    let (ok, _) = run_install_script(failed.path(), 3);
    assert!(!ok, "a failing compile must fail the install");
    assert!(
        leftover_markers(failed.path()).is_empty(),
        "a failed build left its marker behind"
    );

    // Dead, other-boot, and orphan sidecar markers are swept; live same-boot survives.
    let sweep = tempfile::tempdir().unwrap();
    let cache = sweep.path().join("home/.cache/croft");
    std::fs::create_dir_all(&cache).unwrap();
    std::fs::write(cache.join("building.1"), std::process::id().to_string()).unwrap();
    std::fs::write(cache.join("building.2"), "2147483646").unwrap();
    let this_boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok();
    if let Some(boot) = &this_boot {
        std::fs::write(cache.join("building.1.boot"), boot.trim()).unwrap();
        std::fs::write(cache.join("building.3"), std::process::id().to_string()).unwrap();
        std::fs::write(cache.join("building.3.boot"), "another-boot").unwrap();
    }
    std::fs::write(cache.join("building.4.boot"), "orphan").unwrap();
    let (ok, _) = run_install_script(sweep.path(), 0);
    assert!(ok);
    let mut left = leftover_markers(sweep.path());
    left.sort();
    let expect: Vec<String> = if this_boot.is_some() {
        vec!["building.1".into(), "building.1.boot".into()]
    } else {
        vec!["building.1".into()]
    };
    assert_eq!(
        left, expect,
        "only the live build of this boot, and its sidecar, may survive another build"
    );
}

/// #734: zsh aborts on a glob that matches nothing, and the marker
/// sweep's glob matches nothing on every host with an empty cache, so a
/// zsh login shell never reached cargo. It must reach it, and a failed
/// compile must still fail the install.
#[cfg(unix)]
#[test]
fn the_install_script_reaches_cargo_under_zsh() {
    if !crate::lsp::manager::is_on_path("zsh") {
        eprintln!("SKIPPED: zsh not on PATH");
        return;
    }
    let under_zsh = |dir: &Path, cargo_exit| {
        let seen = dir.join("seen");
        let status = install_command_under("zsh", dir, cargo_exit, "exit 1", &seen, None)
            .status()
            .unwrap();
        (
            status.success(),
            std::fs::read_to_string(seen).unwrap_or_default(),
        )
    };
    let tmp = tempfile::tempdir().unwrap();
    let (ok, seen) = under_zsh(tmp.path(), 0);
    assert!(ok, "an empty cache must not stop the install under zsh");
    let mut fields = seen.splitn(3, ' ');
    let own = fields.next().unwrap();
    let marked = fields.next().expect("cargo ran under zsh");
    assert_eq!(own, marked);
    assert!(leftover_markers(tmp.path()).is_empty());
    assert_eq!(
        std::fs::read_to_string(tmp.path().join("home/.cache/croft/install-stamp")).unwrap(),
        "abc123"
    );

    let tmp = tempfile::tempdir().unwrap();
    let (ok, _) = under_zsh(tmp.path(), 3);
    assert!(!ok, "a failing compile must fail the install under zsh");
    assert!(
        !tmp.path().join("home/.cache/croft/install-stamp").exists(),
        "a failed compile must not write the install stamp"
    );
}

/// The tests that signal this process share its handlers and the one
/// caught-signal flag, so they take turns.
#[cfg(unix)]
static SIGNAL_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// #1006: when `croft remote` receives `SIGHUP` (terminal/tmux closed),
/// `wait_child_or_signal` stops waiting promptly, terminates the foreground
/// child, and lets `SshControl::drop` send `ssh -O exit` and remove the
/// `/tmp/croft-ssh-*` socket directory.
#[cfg(unix)]
#[test]
fn sighup_tears_down_remote_child_and_drops_ssh_control_master() {
    let _turn = SIGNAL_TESTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = tempfile::Builder::new()
        .prefix("croft-sighup-master")
        .tempdir()
        .unwrap();
    let socket_dir = dir.path().join("ctl-dir");
    std::fs::create_dir(&socket_dir).unwrap();
    let socket_path = socket_dir.join("ctl");
    let bin = tempfile::Builder::new()
        .prefix("croft-sighup-bin")
        .tempdir()
        .unwrap();
    let log_file = bin.path().join("ssh-exit.log");
    let bin_path = bin.path().to_path_buf();
    let log_for_thread = log_file.clone();
    let socket_dir_for_thread = socket_dir.clone();

    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        crate::proc::stand_in_script(
            &bin_path,
            "ssh",
            &format!("echo \"$*\" >> '{}'\n", log_for_thread.display()),
        );
        let _guard = session::RemoteSignalGuard::install();
        let ssh = SshControl {
            host: String::from("devbox"),
            socket_dir: socket_dir_for_thread.clone(),
            socket_path,
        };
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", "sleep 30"])
            .spawn()
            .expect("spawn sleep child");
        let sender = std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(80));
            unsafe {
                libc::kill(libc::getpid(), libc::SIGHUP);
            }
        });
        let outcome = session::wait_child_or_signal(&mut child).expect("wait succeeds");
        sender.join().unwrap();
        let got_sighup = matches!(outcome, session::ChildWait::Signaled(libc::SIGHUP));
        drop(ssh);
        let _ = tx.send(got_sighup);
    });

    let got_sighup = rx
        .recv_timeout(std::time::Duration::from_secs(5))
        .expect("wait_child_or_signal must wake promptly on SIGHUP");
    assert!(got_sighup, "expected ChildWait::Signaled(SIGHUP)");
    assert!(
        !socket_dir.exists(),
        "SshControl::drop must remove the socket directory after SIGHUP"
    );
    let logged = std::fs::read_to_string(&log_file).unwrap_or_default();
    assert!(
        logged.contains("-O exit devbox"),
        "SshControl::drop must send ssh -O exit on SIGHUP: {logged:?}"
    );
}

/// Send this process `SIGINT` after `delay`, as Ctrl+C at its terminal does.
#[cfg(unix)]
fn interrupt_after(delay: std::time::Duration) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        // SAFETY: signals this process; the test's guard catches it.
        unsafe {
            libc::kill(libc::getpid(), libc::SIGINT);
        }
    })
}

/// #1006: Ctrl+C while the connection is being re-established stops it at
/// once, in the wait between attempts and while an attempt's ssh is still
/// connecting, instead of running out all 30 attempts: croft now catches
/// the signal, so nothing else ends the loop.
#[cfg(unix)]
#[test]
fn ctrl_c_stops_reconnecting_at_once() {
    use std::time::{Duration, Instant};
    let _turn = SIGNAL_TESTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);

    // An offline host: each attempt fails at once, then waits 2 s.
    let offline = tempfile::tempdir().unwrap();
    let log = offline.path().join("ssh.log");
    crate::proc::stand_in_script(
        offline.path(),
        "ssh",
        &format!("echo \"$*\" >> '{}'\nexit 255\n", log.display()),
    );
    let guard = session::RemoteSignalGuard::install();
    let sender = interrupt_after(Duration::from_millis(300));
    let started = Instant::now();
    assert!(session::reconnect_master("devbox").is_none());
    sender.join().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "stopped in the wait, not after it: {:?}",
        started.elapsed()
    );
    let attempts = std::fs::read_to_string(&log).unwrap().lines().count();
    assert!(attempts <= 1, "no attempt after Ctrl+C: {attempts}");
    drop(guard);

    // A host that never answers: the attempt's ssh is still connecting.
    let silent = tempfile::tempdir().unwrap();
    crate::proc::stand_in_script(silent.path(), "ssh", "exec sleep 30\n");
    let _guard = session::RemoteSignalGuard::install();
    let sender = interrupt_after(Duration::from_millis(300));
    let started = Instant::now();
    assert!(session::reconnect_master("devbox").is_none());
    sender.join().unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the connecting ssh was stopped: {:?}",
        started.elapsed()
    );
}

/// #1006: the session master closes itself a minute after its last client
/// leaves, so while croft still needs it with nothing running through it
/// (a first install's download, local build or question) a hold keeps one
/// client attached; the client ends when the hold drops. A master that has
/// gone gives a hold that keeps nothing open, at once.
#[cfg(unix)]
#[test]
fn a_hold_keeps_a_client_on_the_master_until_it_drops() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let log = dir.path().join("ssh.log");
    // The stand-in runs the remote command here, as the host would.
    crate::proc::stand_in_script(
        &bin,
        "ssh",
        &format!(
            "echo \"$*\" >> '{}'\nfor last; do :; done\nexec sh -c \"$last\"\n",
            log.display()
        ),
    );
    let socket_dir = dir.path().join("ctl-dir");
    std::fs::create_dir(&socket_dir).unwrap();
    let ssh = SshControl {
        host: String::from("devbox"),
        socket_path: socket_dir.join("ctl"),
        socket_dir,
    };

    let mut hold = ssh.hold();
    let pid = hold.attached_pid().expect("a client is attached");
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        calls.contains(&format!(
            "-S {} -o ControlMaster=no",
            ssh.socket_path.display()
        )) && calls.contains("devbox echo; cat >/dev/null"),
        "through the master: {calls}"
    );
    std::thread::sleep(std::time::Duration::from_millis(200));
    assert!(hold.still_attached(), "it stays while held");
    drop(hold);
    // SAFETY: probes whether the client's process is gone (reaped).
    let gone = unsafe { libc::kill(pid as libc::pid_t, 0) } != 0;
    assert!(gone, "the client ended with the hold");

    // The master has gone: the client says nothing and ends.
    let gone_bin = dir.path().join("gone");
    std::fs::create_dir(&gone_bin).unwrap();
    crate::proc::stand_in_script(&gone_bin, "ssh", "exit 255\n");
    assert!(ssh.hold().attached_pid().is_none());
}
