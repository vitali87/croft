/// Lightweight process harness over `std::process::Command` + `CARGO_BIN_EXE_croft`,
/// replacing `assert_cmd` (which pulled in `bstr/unicode` -> `regex-automata/dfa-search`
/// and forced Cargo to recompile shared dependencies between `cargo build` and `cargo test`).
struct Command {
    inner: std::process::Command,
    stdin_bytes: Option<Vec<u8>>,
    timeout: Option<std::time::Duration>,
}

struct Assert {
    output: std::process::Output,
}

fn croft_bin() -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_BIN_EXE_croft"))
}

impl Command {
    fn cargo_bin(name: &str) -> Result<Self, String> {
        assert_eq!(name, "croft", "unexpected test binary {name}");
        Ok(Self {
            inner: std::process::Command::new(croft_bin()),
            stdin_bytes: None,
            timeout: None,
        })
    }

    fn arg(&mut self, arg: impl AsRef<std::ffi::OsStr>) -> &mut Self {
        self.inner.arg(arg);
        self
    }

    fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<std::ffi::OsStr>,
    {
        self.inner.args(args);
        self
    }

    fn env(
        &mut self,
        key: impl AsRef<std::ffi::OsStr>,
        val: impl AsRef<std::ffi::OsStr>,
    ) -> &mut Self {
        self.inner.env(key, val);
        self
    }

    fn env_remove(&mut self, key: impl AsRef<std::ffi::OsStr>) -> &mut Self {
        self.inner.env_remove(key);
        self
    }

    fn current_dir(&mut self, dir: impl AsRef<std::path::Path>) -> &mut Self {
        self.inner.current_dir(dir);
        self
    }

    fn write_stdin(&mut self, data: impl Into<Vec<u8>>) -> &mut Self {
        self.stdin_bytes = Some(data.into());
        self
    }

    fn timeout(&mut self, dur: std::time::Duration) -> &mut Self {
        self.timeout = Some(dur);
        self
    }

    fn output(&mut self) -> std::io::Result<std::process::Output> {
        use std::io::{Read as _, Write as _};
        use std::process::Stdio;
        self.inner.stdout(Stdio::piped()).stderr(Stdio::piped());
        if self.stdin_bytes.is_some() {
            self.inner.stdin(Stdio::piped());
        } else {
            self.inner.stdin(Stdio::null());
        }
        let mut child = self.inner.spawn()?;
        let stdin_thread = if let Some(bytes) = self.stdin_bytes.take() {
            child.stdin.take().map(|mut stdin| {
                std::thread::spawn(move || {
                    let _ = stdin.write_all(&bytes);
                })
            })
        } else {
            None
        };
        let mut stdout_pipe = child.stdout.take().expect("piped stdout");
        let mut stderr_pipe = child.stderr.take().expect("piped stderr");
        let out_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout_pipe.read_to_end(&mut buf);
            buf
        });
        let err_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr_pipe.read_to_end(&mut buf);
            buf
        });
        let status = if let Some(limit) = self.timeout {
            let deadline = std::time::Instant::now() + limit;
            loop {
                if let Some(st) = child.try_wait()? {
                    break st;
                }
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        format!("command timed out after {limit:?}"),
                    ));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        } else {
            child.wait()?
        };
        if let Some(t) = stdin_thread {
            let _ = t.join();
        }
        let stdout = out_thread.join().unwrap_or_default();
        let stderr = err_thread.join().unwrap_or_default();
        Ok(std::process::Output {
            status,
            stdout,
            stderr,
        })
    }

    fn assert(&mut self) -> Assert {
        let output = self.output().expect("failed to execute test command");
        Assert { output }
    }
}

impl Assert {
    fn success(self) -> Self {
        assert!(
            self.output.status.success(),
            "expected success, got {:?}\nstdout:\n{}\nstderr:\n{}",
            self.output.status,
            String::from_utf8_lossy(&self.output.stdout),
            String::from_utf8_lossy(&self.output.stderr),
        );
        self
    }

    fn failure(self) -> Self {
        assert!(
            !self.output.status.success(),
            "expected failure, got {:?}\nstdout:\n{}\nstderr:\n{}",
            self.output.status,
            String::from_utf8_lossy(&self.output.stdout),
            String::from_utf8_lossy(&self.output.stderr),
        );
        self
    }

    fn code(self, expected: i32) -> Self {
        assert_eq!(
            self.output.status.code(),
            Some(expected),
            "unexpected exit code\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&self.output.stdout),
            String::from_utf8_lossy(&self.output.stderr),
        );
        self
    }

    fn get_output(&self) -> &std::process::Output {
        &self.output
    }
}

/// #282: smoke-test `--help`, `setup-terminal --help`, `--build-info`, bare
/// `--version`, and failing cleanly on a nonexistent workspace path.
#[test]
fn cli_help_version_build_info_and_nonexistent_path_smoke() {
    let out = Command::cargo_bin("croft")
        .unwrap()
        .arg("--help")
        .assert()
        .success();
    let help = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(help.contains("Usage:"), "stdout was: {help}");
    assert!(help.contains("setup-terminal"), "stdout was: {help}");

    Command::cargo_bin("croft")
        .unwrap()
        .args(["setup-terminal", "--help"])
        .assert()
        .success();

    let out = Command::cargo_bin("croft")
        .unwrap()
        .arg("--build-info")
        .assert()
        .success();
    let build_info = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(
        build_info.contains(env!("CARGO_PKG_VERSION")) && build_info.contains("built "),
        "--build-info carries version and build time: {build_info}"
    );

    let out = Command::cargo_bin("croft")
        .unwrap()
        .arg("--version")
        .assert()
        .success();
    let version = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert_eq!(
        version.trim(),
        format!("croft {}", env!("CARGO_PKG_VERSION")),
        "--version stays bare"
    );

    Command::cargo_bin("croft")
        .unwrap()
        .arg("/nonexistent/path/that/does/not/exist/abc123")
        .assert()
        .failure();
}

/// The remote launch script runs `croft session-host --probe` (and the
/// collab-relay twin) over SSH on every connect as a pure liveness check.
/// A remote macOS host hands SSH sessions the stripped launchd PATH, so if
/// the GUI-PATH repair ran before the probe early-out, every attach would
/// stall on a login-shell probe — against the "remote attach never waits"
/// invariant. The probe subcommands must answer without consulting a shell.
#[test]
fn probe_subcommands_answer_instantly_even_with_a_stripped_path() {
    let dir = tempfile::tempdir().unwrap();
    let slow_shell = dir.path().join("slow-shell");
    std::fs::write(&slow_shell, "#!/bin/sh\nsleep 30\n").unwrap();
    let mut perm = std::fs::metadata(&slow_shell).unwrap().permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perm, 0o755);
    std::fs::set_permissions(&slow_shell, perm).unwrap();
    for sub in ["session-host", "collab-relay"] {
        let start = std::time::Instant::now();
        Command::cargo_bin("croft")
            .unwrap()
            .args([sub, "--probe"])
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("SHELL", &slow_shell)
            .assert()
            .success();
        // The discriminant is the 30s sleeping shell: a probe that runs the
        // PATH repair blocks on it, one that early-outs answers in well
        // under a second (#50 gives load headroom).
        assert!(
            start.elapsed() < std::time::Duration::from_secs(15),
            "{sub} --probe took {:?} with a stripped PATH",
            start.elapsed()
        );
    }
}

/// #917: `croft pr` without a usable GitHub CLI says so in the shell, in
/// one line naming the fix, instead of opening an editor whose review tab
/// can never load.
#[test]
fn pr_without_a_usable_gh_says_how_to_fix_it_before_starting() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let pr = |expected: &str| {
        let out = Command::cargo_bin("croft")
            .unwrap()
            .args(["pr", "42"])
            .current_dir(tmp.path())
            .env("PATH", &bin)
            .env("HOME", tmp.path())
            // A token in the environment would vouch for the stand-in.
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_ENTERPRISE_TOKEN")
            .env_remove("GITHUB_ENTERPRISE_TOKEN")
            .timeout(std::time::Duration::from_secs(30))
            .assert()
            .failure()
            .code(1);
        let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
        assert!(stderr.starts_with("croft pr: "), "{stderr}");
        assert!(stderr.contains(expected), "{stderr}");
        assert_eq!(stderr.trim().lines().count(), 1, "{stderr}");
    };
    pr("install it from https://cli.github.com, then run gh auth login");
    let gh = bin.join("gh");
    std::fs::write(&gh, "#!/bin/sh\necho 'no oauth token found' >&2\nexit 1\n").unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    pr("not signed in; run gh auth login");
}

/// A workspace with a devcontainer.json, and a stand-in `docker` that logs
/// each call to `docker.log` and knows one container for it, made from an
/// older config with its workspace at `/workspaces/before-the-edit`.
/// `docker top` lists `$DOCKER_TOP` as its processes, or fails for `fail`.
#[cfg(unix)]
fn devcontainer_with_a_stale_container() -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let ws = tmp.path().join("ws/.devcontainer");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(
        ws.join("devcontainer.json"),
        "// A comment added since.\n{ \"image\": \"ubuntu:24.04\" }\n",
    )
    .unwrap();
    let bin = tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let docker = bin.join("docker");
    std::fs::write(
        &docker,
        r#"#!/bin/sh
echo "$*" >> "$DOCKER_LOG"
case "$1" in
  ps) echo c0ffee000001 ;;
  image) case "$5" in
    onbuild:test) echo '{"User":"dev","OnBuild":["COPY requirements.txt /app/requirements.txt"]}' ;;
    *) echo '{}' ;;
  esac ;;
  build) case "$*" in *" -") /bin/cat >/dev/null ;; esac ;;
  inspect) case "$3" in
    *Running*) echo true ;;
    *Labels*) echo older-config ;;
    *WorkingDir*) echo /workspaces/before-the-edit ;;
  esac ;;
  top) [ "$DOCKER_TOP" = fail ] && exit 1
    echo 'UID PID PPID C STIME TTY TIME CMD'; echo "$DOCKER_TOP" ;;
  exec) case "$*" in
    *uname*) echo x86_64 ;;
    *fail-hook*) exit 23 ;;
    *--receive-config)
      [ "$DOCKER_TOP" = fail-sync ] && exit 27
      export HOME="$HOME/container home"
      export XDG_CONFIG_HOME="$HOME/custom config"
      exec "$CROFT_DEVCONTAINER_BINARY" devcontainer --receive-config ;;
  esac ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
    tmp
}

#[cfg(unix)]
fn run_devcontainer(tmp: &std::path::Path, args: &[&str], top: &str) -> Assert {
    Command::cargo_bin("croft")
        .unwrap()
        .arg("devcontainer")
        .arg(tmp.join("ws"))
        .args(args)
        .env("PATH", tmp.join("bin"))
        .env("HOME", tmp)
        .env("DOCKER_LOG", tmp.join("docker.log"))
        .env("DOCKER_TOP", top)
        .env_remove("DOCKER_CONTENT_TRUST")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_CACHE_HOME")
        .env("CROFT_DEVCONTAINER_BINARY", env!("CARGO_BIN_EXE_croft"))
        .timeout(std::time::Duration::from_secs(90))
        .assert()
}

/// A fake Docker forwards the batch to a real receiver with a different
/// HOME and XDG config directory. Run twice to exercise container reuse.
#[cfg(unix)]
#[test]
fn devcontainer_syncs_as_remote_user_and_preserves_container_edits() {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    let tmp = devcontainer_with_a_stale_container();
    let home = tmp.path();
    fs::write(
        home.join("ws/.devcontainer/devcontainer.json"),
        r#"{"image":"ubuntu","remoteUser":"dev"}"#,
    )
    .unwrap();
    let host = home.join(".config/croft");
    let remote = home.join("container home/custom config/croft");
    fs::create_dir_all(&host).unwrap();
    fs::create_dir_all(&remote).unwrap();
    fs::write(
        host.join("config.json"),
        r#"{
        // Only the appearance should cross.
        "theme": "light", "mcp_consented": ["private-server"],
        "suppress_terminal_warning": true,
        "config_sync_excluded_files": ["matchers.json"],
    }"#,
    )
    .unwrap();
    fs::write(remote.join("config.json"), "{}").unwrap();
    fs::write(remote.join("macros.json"), "from image").unwrap();
    for name in ["keybindings", "snippets", "macros", "matchers", "triggers"] {
        fs::write(host.join(format!("{name}.json")), "[]\n").unwrap();
    }
    run_devcontainer(home, &[], "").success();
    let read = |name: &str| fs::read_to_string(remote.join(name)).unwrap();
    assert_eq!(read("config.json"), "{}");
    let layer: serde_json::Value = serde_json::from_str(&read("config.synced.json")).unwrap();
    assert_eq!(layer, serde_json::json!({"theme":"light"}));
    assert_eq!(read("macros.json"), "from image");
    assert!(!remote.join("matchers.json").exists());
    for name in ["triggers.json", "keybindings.json", "snippets.json"] {
        assert_eq!(read(name), "[]\n");
        assert_eq!(
            fs::metadata(remote.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    let log = fs::read_to_string(home.join("docker.log")).unwrap();
    assert!(log.contains("exec -i -u dev -w /workspaces/before-the-edit c0ffee000001 /usr/local/bin/croft devcontainer --receive-config"), "{log}");
    assert!(
        log.contains("exec -it -e CROFT_DEVCONTAINER_DISMISS_TERMINAL_WARNING=1"),
        "{log}"
    );
    assert!(!log.contains("private-server"));

    fs::write(remote.join("snippets.json"), "container edit").unwrap();
    fs::write(host.join("snippets.json"), "host edit").unwrap();
    fs::write(host.join("keybindings.json"), "[{}]").unwrap();
    run_devcontainer(home, &[], "").success();
    assert_eq!(read("snippets.json"), "container edit");
    assert_eq!(read("keybindings.json"), "[{}]");

    fs::remove_file(remote.join("snippets.json")).unwrap();
    fs::write(
        host.join("config.json"),
        r#"{"config_sync_excluded_hosts":["DevContainer"],"suppress_terminal_warning":true}"#,
    )
    .unwrap();
    fs::remove_file(home.join("docker.log")).unwrap();
    run_devcontainer(home, &[], "").success();
    let log = fs::read_to_string(home.join("docker.log")).unwrap();
    assert!(!log.contains("--receive-config") && !log.contains("DISMISS_TERMINAL_WARNING"));
    assert!(!remote.join("snippets.json").exists());
}

#[cfg(unix)]
#[test]
fn devcontainer_config_receiver_failure_still_opens_the_workspace() {
    let tmp = devcontainer_with_a_stale_container();
    let host = tmp.path().join(".config/croft");
    std::fs::create_dir_all(&host).unwrap();
    std::fs::write(host.join("triggers.json"), "[]").unwrap();
    let out = run_devcontainer(tmp.path(), &[], "fail-sync").success();
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("config sync failed"));
    let log = std::fs::read_to_string(tmp.path().join("docker.log")).unwrap();
    assert!(log.contains("exec -it"), "{log}");
}

/// #1209 review fix: `croft devcontainer` activates the selected host profile
/// (global `<config>/profile` or workspace `.croft/profile`), sends profiled
/// settings/shortcuts/snippets from that profile, keeps shared files from the
/// base config dir, and honors exclusions saved in the selected profile.
#[cfg(unix)]
#[test]
fn devcontainer_syncs_selected_host_profile_and_honors_its_exclusions() {
    use std::fs;
    let tmp = devcontainer_with_a_stale_container();
    let home = tmp.path();
    let host = home.join(".config/croft");
    let work = host.join("profiles/work");
    let optout = host.join("profiles/optout");
    let remote = home.join("container home/custom config/croft");
    fs::create_dir_all(&work).unwrap();
    fs::create_dir_all(&optout).unwrap();
    fs::create_dir_all(&remote).unwrap();

    // Default profile has different values and no exclusions.
    fs::write(host.join("config.json"), r#"{"theme":"dark"}"#).unwrap();
    fs::write(host.join("keybindings.json"), "default-keys\n").unwrap();
    fs::write(host.join("snippets.json"), "default-snippets\n").unwrap();
    fs::write(host.join("triggers.json"), "shared-triggers\n").unwrap();

    // Global selected profile "work" overrides profiled files and excludes snippets.
    fs::write(host.join("profile"), "work\n").unwrap();
    fs::write(
        work.join("config.json"),
        r#"{"theme":"light","suppress_terminal_warning":true,"config_sync_excluded_files":["snippets.json"]}"#,
    )
    .unwrap();
    fs::write(work.join("keybindings.json"), "work-keys\n").unwrap();
    fs::write(work.join("snippets.json"), "work-snippets\n").unwrap();

    run_devcontainer(home, &[], "").success();
    let layer: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(remote.join("config.synced.json")).unwrap())
            .unwrap();
    assert_eq!(layer, serde_json::json!({"theme":"light"}));
    assert_eq!(
        fs::read_to_string(remote.join("keybindings.json")).unwrap(),
        "work-keys\n"
    );
    assert!(
        !remote.join("snippets.json").exists(),
        "profile exclusion must block snippets.json"
    );
    assert_eq!(
        fs::read_to_string(remote.join("triggers.json")).unwrap(),
        "shared-triggers\n"
    );
    let log = fs::read_to_string(home.join("docker.log")).unwrap();
    assert!(
        log.contains("CROFT_DEVCONTAINER_DISMISS_TERMINAL_WARNING=1"),
        "{log}"
    );

    // When the container user also has an active profile selected, profiled
    // files install into that profile directory while shared files stay in the
    // base container config dir.
    let container_prof = remote.join("profiles/cprof");
    fs::create_dir_all(&container_prof).unwrap();
    fs::write(remote.join("profile"), "cprof\n").unwrap();
    fs::write(work.join("keybindings.json"), "work-keys-v2\n").unwrap();
    run_devcontainer(home, &[], "").success();
    let prof_layer: serde_json::Value = serde_json::from_str(
        &fs::read_to_string(container_prof.join("config.synced.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(prof_layer, serde_json::json!({"theme":"light"}));
    assert_eq!(
        fs::read_to_string(container_prof.join("keybindings.json")).unwrap(),
        "work-keys-v2\n"
    );
    assert!(
        !container_prof.join("triggers.json").exists(),
        "shared triggers.json belongs in the base container config dir"
    );

    // Workspace `.croft/profile` selecting an opt-out profile disables sync.
    fs::write(
        optout.join("config.json"),
        r#"{"config_sync_excluded_hosts":["devcontainer"]}"#,
    )
    .unwrap();
    fs::create_dir_all(home.join("ws/.croft")).unwrap();
    fs::write(home.join("ws/.croft/profile"), "optout\n").unwrap();
    fs::remove_file(home.join("docker.log")).unwrap();
    run_devcontainer(home, &[], "").success();
    let log = fs::read_to_string(home.join("docker.log")).unwrap();
    assert!(!log.contains("--receive-config"), "{log}");
    assert!(
        !log.contains("CROFT_DEVCONTAINER_DISMISS_TERMINAL_WARNING=1"),
        "{log}"
    );
}

/// `postAttachCommand` runs inside the mounted workspace before `exec -it` on
/// every attach, and a failing hook preserves the container without attaching.
#[cfg(unix)]
#[test]
fn devcontainer_post_attach_runs_every_attach_and_preserves_container_on_failure() {
    let tmp = devcontainer_with_a_stale_container();
    std::fs::write(
        tmp.path().join("ws/.devcontainer/devcontainer.json"),
        r#"{
            "image": "ubuntu",
            "remoteUser": "dev",
            "postAttachCommand": "${containerWorkspaceFolder}/.devcontainer/container-post-attach.sh"
        }"#,
    )
    .unwrap();
    for _ in 0..2 {
        run_devcontainer(tmp.path(), &[], "").success();
    }
    let calls = std::fs::read_to_string(tmp.path().join("docker.log")).unwrap();
    let hook = "exec -u dev -w /workspaces/before-the-edit c0ffee000001 sh -c /workspaces/before-the-edit/.devcontainer/container-post-attach.sh";
    let relevant: Vec<_> = calls
        .lines()
        .filter(|l| *l == hook || l.starts_with("exec -it"))
        .collect();
    assert_eq!(relevant.len(), 4, "{calls}");
    for pair in relevant.chunks_exact(2) {
        assert_eq!(pair[0], hook);
        assert!(pair[1].starts_with("exec -it"));
    }

    // A failing hook keeps the container for retry and skips `exec -it`.
    let tmp = devcontainer_with_a_stale_container();
    std::fs::write(
        tmp.path().join("ws/.devcontainer/devcontainer.json"),
        r#"{"image":"ubuntu","postAttachCommand":{"first":["fail-hook"],"second":"echo ok"}}"#,
    )
    .unwrap();
    let out = run_devcontainer(tmp.path(), &[], "").failure();
    assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("postAttachCommand exited"));
    let calls = std::fs::read_to_string(tmp.path().join("docker.log")).unwrap();
    assert!(calls.contains("c0ffee000001 fail-hook"), "{calls}");
    assert!(calls.contains("c0ffee000001 sh -c echo ok"), "{calls}");
    assert!(
        !calls.contains("rm -f") && !calls.contains("exec -it"),
        "{calls}"
    );
}

/// #1110: a changed `devcontainer.json` keeps the existing container and warns
/// to use `--rebuild`; `--rebuild` refuses while croft is running in the
/// container or when `docker top` fails, then replaces it once idle.
#[cfg(unix)]
#[test]
fn devcontainer_config_change_keeps_container_and_rebuild_checks_running_croft() {
    let tmp = devcontainer_with_a_stale_container();
    let out = run_devcontainer(tmp.path(), &[], "root 42 0 0 10:01 pts/0 00:00:01 sh").success();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(
        stderr.contains(
            "devcontainer.json changed since this container was created; run \
             `croft devcontainer --rebuild` to recreate it"
        ),
        "{stderr}"
    );
    let log = tmp.path().join("docker.log");
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(!calls.contains("rm "), "{calls}");
    let attach = calls.lines().find(|l| l.starts_with("exec -it")).unwrap();
    assert!(
        attach.ends_with("-w /workspaces/before-the-edit c0ffee000001 /usr/local/bin/croft /workspaces/before-the-edit"),
        "{attach}"
    );

    let attached = "root 42 0 0 10:01 pts/0 00:00:01 /usr/local/bin/croft /workspaces/ws";
    let out = run_devcontainer(tmp.path(), &["--rebuild"], attached).failure();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(
        stderr.contains("croft is still running in this container, in another terminal"),
        "{stderr}"
    );
    let out = run_devcontainer(tmp.path(), &["--rebuild"], "fail").failure();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(
        stderr.contains("can't tell whether croft is running in the container"),
        "{stderr}"
    );
    assert!(!std::fs::read_to_string(&log).unwrap().contains("rm "));

    run_devcontainer(tmp.path(), &["--rebuild"], "root 7 0 0 10:01 ? 00:00:00 sh").success();
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(calls.contains("rm -f c0ffee000001"), "{calls}");
}

/// On Linux, UID image preparation (`image inspect`/`pull`/`build`) is skipped
/// whenever UID mapping is disabled/unnecessary or when content trust is enabled.
#[cfg(target_os = "linux")]
#[test]
fn devcontainer_skips_uid_image_prep_when_unnecessary_or_signed() {
    for (config, expected_run) in [
        (
            r#"{"image":"ubuntu:24.04","remoteUser":"dev","updateRemoteUserUID":false}"#,
            "--entrypoint sh ubuntu:24.04 -c ",
        ),
        (
            r#"{"image":"ubuntu:24.04","containerUser":"dev","remoteUser":"root:staff"}"#,
            "--entrypoint sh ubuntu:24.04 -c ",
        ),
        (
            r#"{"image":"ubuntu:24.04","containerUser":"1000:100"}"#,
            "--entrypoint sh ubuntu:24.04 -c ",
        ),
        (
            r#"{"image":"ubuntu:24.04","containerUser":"dev","runArgs":["--user","1000"]}"#,
            "--entrypoint sh ubuntu:24.04 -c ",
        ),
        (
            r#"{"image":"signed:test","remoteUser":"dev","runArgs":["--disable-content-trust=false","--pull=always"]}"#,
            "--disable-content-trust=false --pull=always --entrypoint sh signed:test ",
        ),
    ] {
        let tmp = devcontainer_with_a_stale_container();
        std::fs::write(
            tmp.path().join("ws/.devcontainer/devcontainer.json"),
            config,
        )
        .unwrap();
        run_devcontainer(tmp.path(), &["--rebuild"], "").success();
        let calls = std::fs::read_to_string(tmp.path().join("docker.log")).unwrap();
        let run = calls
            .lines()
            .find(|call| call.starts_with("run "))
            .expect("docker run");
        assert!(run.contains(expected_run), "{config}: {run}");
        for call in calls.lines() {
            assert!(
                !["image inspect ", "pull ", "build "]
                    .iter()
                    .any(|prefix| call.starts_with(*prefix)),
                "unexpected UID image preparation for {config}: {call}"
            );
        }
    }
}

/// On Linux (non-root), an image declaring `ONBUILD` triggers is run directly
/// with a stderr note explaining why UID remapping was skipped.
#[cfg(target_os = "linux")]
#[test]
fn devcontainer_runs_the_onbuild_image_directly_and_explains_the_uid_skip() {
    // SAFETY: getuid takes no arguments and cannot fail. Root skips UID remapping.
    if unsafe { libc::getuid() } == 0 {
        return;
    }
    let tmp = devcontainer_with_a_stale_container();
    std::fs::write(
        tmp.path().join("ws/.devcontainer/devcontainer.json"),
        r#"{"image":"onbuild:test","remoteUser":"dev"}"#,
    )
    .unwrap();
    let out = run_devcontainer(tmp.path(), &["--rebuild"], "").success();
    let stderr = String::from_utf8_lossy(&out.get_output().stderr);
    assert!(
        stderr
            .contains("skipping UID mapping for onbuild:test: the image declares ONBUILD triggers"),
        "{stderr}"
    );
    let calls = std::fs::read_to_string(tmp.path().join("docker.log")).unwrap();
    assert!(
        !calls.lines().any(|call| call.starts_with("build ")),
        "{calls}"
    );
    let run = calls
        .lines()
        .find(|call| call.starts_with("run "))
        .expect("docker run");
    assert!(run.contains("--entrypoint sh onbuild:test -c "), "{run}");
}

/// On Linux (non-root), `--pull=always` pulls the base image before inspecting
/// and building the UID-mapped derivative image, forwarding platform and user flags.
#[cfg(target_os = "linux")]
#[test]
fn devcontainer_pulls_the_base_before_building_the_uid_image() {
    // SAFETY: getuid takes no arguments and cannot fail. Root skips UID remapping.
    if unsafe { libc::getuid() } == 0 {
        return;
    }
    for (pull, should_pull) in [
        (r#""--pull=always""#, true),
        (r#""--pull", "always""#, true),
        (r#""--pull=always", "--pull=never""#, false),
        (r#""--pull=missing""#, false),
    ] {
        let tmp = devcontainer_with_a_stale_container();
        std::fs::write(
            tmp.path().join("ws/.devcontainer/devcontainer.json"),
            format!(
                r#"{{"image":"ubuntu:24.04","containerUser":"app","remoteUser":"dev","runArgs":["--platform","linux/arm64","-u","1000:1000","--label","--pull=never","--read-only",{pull}]}}"#
            ),
        )
        .unwrap();
        run_devcontainer(tmp.path(), &["--rebuild"], "").success();
        let log = std::fs::read_to_string(tmp.path().join("docker.log")).unwrap();
        let mut calls = log.lines().filter(|line| {
            ["pull ", "image inspect ", "build ", "run "]
                .into_iter()
                .any(|prefix| line.starts_with(prefix))
        });
        if should_pull {
            assert_eq!(
                calls.next(),
                Some("pull --platform linux/arm64 ubuntu:24.04"),
                "{log}"
            );
        }
        assert_eq!(
            calls.next(),
            Some("image inspect -f {{json .Config}} --platform linux/arm64 ubuntu:24.04"),
            "{log}"
        );
        let build = calls.next().unwrap();
        let tag = build
            .strip_prefix("build -t ")
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap();
        assert!(
            tag.contains("-uid-") && build.contains("BASE=ubuntu:24.04"),
            "{log}"
        );
        assert!(
            build.contains("--build-arg CONTAINER_USER=1000:1000 "),
            "{log}"
        );
        assert!(build.contains("--build-arg HOST_GID= "), "{log}");
        assert!(build.contains(" --platform linux/arm64 "), "{log}");
        let run = calls.next().unwrap();
        assert!(
            run.contains(&format!(
                "--platform linux/arm64 -u 1000:1000 --label --pull=never --read-only --entrypoint sh {tag} -c "
            )),
            "{log}"
        );
        assert_eq!(run.matches("--pull").count(), 1, "{log}");
        assert!(calls.next().is_none(), "{log}");
    }
}

/// Activation detaches a relay for the workspace; reap the ones under
/// `home` so test runs do not accumulate idle processes.
fn reap_pair_relays(home: &std::path::Path) {
    let sessions = home.join(".cache/croft/sessions");
    if let Ok(entries) = std::fs::read_dir(&sessions) {
        for e in entries.filter_map(|e| e.ok()) {
            let p = e.path();
            if p.to_string_lossy().ends_with(".collab.sock") {
                let _ = std::process::Command::new("pkill")
                    .args(["-f", &p.to_string_lossy()])
                    .status();
            }
        }
    }
}

/// #1907: the persisted pair record keeps a custom backend endpoint, model,
/// and navigator name across `--off` and plain re-activation; an explicit
/// provider switch clears the old backend's endpoint/model and an explicit
/// `--name` updates the name.
#[test]
fn pair_persists_backend_and_name_across_off_and_reactivation() {
    // Short `/tmp/h*` homes keep the relay socket under the AF_UNIX 104-byte limit.
    let run_pair = |home: &std::path::Path, ws: &std::path::Path, args: &[&str]| {
        let out = Command::cargo_bin("croft")
            .unwrap()
            .args(args)
            .arg("--workspace")
            .arg(ws)
            .env("HOME", home)
            .env_remove("XDG_STATE_HOME")
            .assert()
            .success();
        String::from_utf8(out.get_output().stdout.clone()).unwrap()
    };
    let read_record = |home: &std::path::Path| {
        let dir = home.join(".local/state/croft/pair");
        let path = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .find(|p| p.to_string_lossy().ends_with(".pair.json"))
            .expect("a pair record exists");
        std::fs::read_to_string(path).unwrap()
    };

    // Custom ollama endpoint & model survive `--off` and plain re-activation,
    // then clear cleanly on an explicit switch to claude.
    let home = tempfile::Builder::new()
        .prefix("h")
        .tempdir_in("/tmp")
        .unwrap();
    let ws = tempfile::tempdir().unwrap();
    run_pair(
        home.path(),
        ws.path(),
        &[
            "pair",
            "--provider",
            "ollama",
            "--model",
            "qwen3-coder:30b",
            "--base-url",
            "http://localhost:9999",
        ],
    );
    assert!(read_record(home.path()).contains("http://localhost:9999"));
    run_pair(
        home.path(),
        ws.path(),
        &["pair", "--provider", "ollama", "--off"],
    );
    let r = read_record(home.path());
    assert!(
        r.contains("\"enabled\":false") && r.contains("http://localhost:9999"),
        "{r}"
    );
    run_pair(home.path(), ws.path(), &["pair"]);
    let r = read_record(home.path());
    assert!(
        r.contains("\"enabled\":true")
            && r.contains("\"provider\":\"local\"")
            && r.contains("http://localhost:9999")
            && r.contains("qwen3-coder:30b"),
        "{r}"
    );
    run_pair(home.path(), ws.path(), &["pair", "--provider", "claude"]);
    let r = read_record(home.path());
    assert!(r.contains("\"provider\":\"claude\""), "{r}");
    assert!(
        !r.contains("http://localhost:9999") && !r.contains("qwen3-coder:30b"),
        "{r}"
    );
    reap_pair_relays(home.path());

    // #1907: custom navigator name survives `--off` and plain re-activation.
    let home2 = tempfile::Builder::new()
        .prefix("h")
        .tempdir_in("/tmp")
        .unwrap();
    let ws2 = tempfile::tempdir().unwrap();
    run_pair(
        home2.path(),
        ws2.path(),
        &[
            "pair",
            "--name",
            "navigator",
            "--model",
            "claude-haiku-4-5-20251001",
        ],
    );
    assert!(read_record(home2.path()).contains("\"name\":\"navigator\""));
    run_pair(home2.path(), ws2.path(), &["pair", "--off"]);
    let r = read_record(home2.path());
    assert!(
        r.contains("\"enabled\":false") && r.contains("\"name\":\"navigator\""),
        "{r}"
    );
    let out = run_pair(home2.path(), ws2.path(), &["pair"]);
    let r = read_record(home2.path());
    assert!(
        r.contains("\"enabled\":true")
            && r.contains("\"name\":\"navigator\"")
            && r.contains("claude-haiku-4-5-20251001"),
        "{r}"
    );
    assert!(out.contains("navigator 'navigator' active"), "{out}");
    run_pair(home2.path(), ws2.path(), &["pair", "--name", "other"]);
    assert!(read_record(home2.path()).contains("\"name\":\"other\""));
    reap_pair_relays(home2.path());
}

/// Decode the raw-byte `"path":[...]` JSON payload sent over `CROFT_VIEW_SOCK`.
fn decode_view_wire_path(request: &str) -> Vec<u8> {
    request
        .trim()
        .trim_start_matches("{\"path\":[")
        .trim_end_matches("]}")
        .split(',')
        .map(|n| n.trim().parse::<u8>().expect("the wire is a byte array"))
        .collect()
}

/// Accept one connection per entry in `replies`, read one request line, and
/// optionally send a reply (`None` closes without replying).
fn spawn_view_server(
    listener: std::os::unix::net::UnixListener,
    replies: &'static [Option<&'static [u8]>],
) -> std::thread::JoinHandle<Vec<String>> {
    use std::io::{BufRead, BufReader, Write};
    std::thread::spawn(move || {
        let mut requests = Vec::with_capacity(replies.len());
        for &reply in replies {
            let (mut stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            if let Some(bytes) = reply {
                stream.write_all(bytes).unwrap();
            }
            requests.push(line);
        }
        requests
    })
}

/// #362: `croft view` refuses missing/empty/stale sockets, missing files,
/// `--as` on a named file, invalid `--as` extensions, and empty pipes without
/// leaving a staging directory behind.
#[test]
fn view_rejects_missing_socket_stale_socket_missing_file_and_bad_as_usage() {
    // Missing socket (unset) exits 1 with a single-line explanation.
    let out = Command::cargo_bin("croft")
        .unwrap()
        .env_remove("CROFT_VIEW_SOCK")
        .args(["view", "Cargo.toml"])
        .assert()
        .failure()
        .code(1);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("croft view needs a croft"), "{stderr}");
    assert_eq!(
        stderr.lines().filter(|l| !l.trim().is_empty()).count(),
        1,
        "one line, not a backtrace: {stderr}"
    );

    // Empty socket variable reads as absent.
    let out = Command::cargo_bin("croft")
        .unwrap()
        .env("CROFT_VIEW_SOCK", "")
        .args(["view", "Cargo.toml"])
        .assert()
        .failure()
        .code(1);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("croft view needs a croft"), "{stderr}");

    let tmp = tempfile::tempdir().unwrap();
    // Stale socket names the vanished croft.
    let out = Command::cargo_bin("croft")
        .unwrap()
        .env("CROFT_VIEW_SOCK", tmp.path().join("nobody.sock"))
        .args(["view", "Cargo.toml"])
        .assert()
        .failure()
        .code(1);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("is gone"), "{stderr}");

    // Live socket: client-side refusals for missing file, `--as` misuse, empty stdin.
    let sock = tmp.path().join("v.sock");
    let _listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    std::fs::write(tmp.path().join("data.log"), b"a,b\n1,2\n").unwrap();

    let out = Command::cargo_bin("croft")
        .unwrap()
        .env("CROFT_VIEW_SOCK", &sock)
        .current_dir(tmp.path())
        .args(["view", "nope.pdf"])
        .assert()
        .failure()
        .code(1);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(
        stderr.contains("no such file") && stderr.contains("nope.pdf"),
        "{stderr}"
    );

    let out = Command::cargo_bin("croft")
        .unwrap()
        .env("CROFT_VIEW_SOCK", &sock)
        .current_dir(tmp.path())
        .args(["view", "data.log", "--as", "csv"])
        .assert()
        .failure()
        .code(1);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(
        stderr.contains("--as") && stderr.contains("piped"),
        "{stderr}"
    );

    let out = Command::cargo_bin("croft")
        .unwrap()
        .env("CROFT_VIEW_SOCK", &sock)
        .env("HOME", &home)
        .current_dir(tmp.path())
        .write_stdin("a,b\n1,2\n")
        .args(["view", "-", "--as", "../x"])
        .assert()
        .failure()
        .code(1);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("--as"), "{stderr}");
    assert!(!home.join(".cache/croft/view-stdin").exists());

    let out = Command::cargo_bin("croft")
        .unwrap()
        .env("CROFT_VIEW_SOCK", &sock)
        .env("HOME", &home)
        .current_dir(tmp.path())
        .write_stdin("")
        .args(["view", "-"])
        .assert()
        .failure()
        .code(1);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("nothing arrived on stdin"), "{stderr}");
    assert!(!home.join(".cache/croft/view-stdin").exists());
}

/// #362 end to end: `croft view <file>` sends the cwd-resolved path bytes over
/// the socket, and `croft view -` stages piped content at mode `0600` under a
/// sniffed extension in `$HOME/.cache/croft` and sends that path.
#[test]
fn view_sends_resolved_file_and_stages_piped_content_over_socket() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let sock = tmp.path().join("v.sock");
    let target = tmp.path().join("report.txt");
    std::fs::write(&target, b"hello").unwrap();

    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let server = spawn_view_server(
        listener,
        &[
            Some(b"{\"status\":\"ok\"}\n"),
            Some(b"{\"status\":\"ok\"}\n"),
        ],
    );

    Command::cargo_bin("croft")
        .unwrap()
        .env("CROFT_VIEW_SOCK", &sock)
        .current_dir(tmp.path())
        .args(["view", "report.txt"])
        .assert()
        .success();

    Command::cargo_bin("croft")
        .unwrap()
        .env("CROFT_VIEW_SOCK", &sock)
        .env("HOME", &home)
        .current_dir(tmp.path())
        .write_stdin("a,b\n1,2\n")
        .args(["view", "-"])
        .assert()
        .success();

    let requests = server.join().unwrap();
    let received =
        std::path::PathBuf::from(String::from_utf8(decode_view_wire_path(&requests[0])).unwrap());
    assert_eq!(
        received.canonicalize().unwrap_or(received),
        target.canonicalize().unwrap_or(target),
        "server must receive path resolved against client cwd"
    );

    let staged =
        std::path::PathBuf::from(String::from_utf8(decode_view_wire_path(&requests[1])).unwrap());
    assert_eq!(staged.extension().and_then(|e| e.to_str()), Some("csv"));
    assert!(staged.starts_with(home.join(".cache").join("croft")));
    let meta = std::fs::metadata(&staged).expect("staged file exists");
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::read(&staged).unwrap(), b"a,b\n1,2\n");
}

/// The wire carries a path as raw bytes so a filename that is not UTF-8
/// survives. That is only true if the CLI takes the argument as an
/// `OsString`: a `String` parameter throws the bytes away one call before
/// the encoding that preserves them, which is where this started.
///
/// Not on macOS: APFS rejects a filename that is not valid UTF-8, so the
/// fixture cannot be created there and the test would fail for a reason
/// that has nothing to do with the wire.
#[cfg(all(unix, not(target_os = "macos")))]
#[test]
fn view_transmits_a_non_utf8_filename_byte_for_byte() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("v.sock");
    let name = OsStr::from_bytes(b"od\xffd.txt");
    let target = tmp.path().join(name);
    std::fs::write(&target, b"x").unwrap();
    assert!(
        target.to_str().is_none(),
        "fixture must be invalid UTF-8, or this test proves nothing"
    );
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let server = spawn_view_server(listener, &[Some(b"{\"status\":\"ok\"}\n")]);

    Command::cargo_bin("croft")
        .unwrap()
        .env("CROFT_VIEW_SOCK", &sock)
        .current_dir(tmp.path())
        .arg("view")
        .arg(name)
        .assert()
        .success();

    let requests = server.join().unwrap();
    let bytes = decode_view_wire_path(&requests[0]);
    assert!(
        bytes.contains(&0xff),
        "the 0xff byte must reach the server intact, got {bytes:?}"
    );
    assert_eq!(std::path::PathBuf::from(OsStr::from_bytes(&bytes)), target);
}

/// #848 end to end: `croft edit --wait` on a file that does not exist yet
/// creates it empty, asks the croft to open it, and returns once a probe
/// says its tab closed. That is what `EDITOR="croft edit --wait"` needs from
/// a tool that names a file it has not written, and it used to be refused.
#[test]
fn edit_wait_creates_a_new_file_opens_it_and_returns_once_it_closes() {
    let tmp = tempfile::tempdir().unwrap();
    let sock = tmp.path().join("v.sock");
    let target = tmp.path().join("TODO.md");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    let server = spawn_view_server(
        listener,
        &[
            Some(b"{\"status\":\"ok\"}\n"),
            Some(b"{\"status\":\"err\",\"message\":\"closed\"}\n"),
        ],
    );

    Command::cargo_bin("croft")
        .unwrap()
        .env("CROFT_VIEW_SOCK", &sock)
        .current_dir(tmp.path())
        .args(["edit", "--wait", "TODO.md"])
        .assert()
        .success();

    let requests = server.join().unwrap();
    assert!(
        !requests[0].contains("probe"),
        "first the open: {requests:?}"
    );
    assert!(
        requests[1].contains("\"probe\":true"),
        "then the wait's probe: {requests:?}"
    );
    assert_eq!(
        std::fs::read(&target).unwrap(),
        b"",
        "the new file was created, empty"
    );
}

/// #848: `croft edit` error paths name `croft edit` (never `croft view`),
/// refuse missing parent directories without touching the socket, roll back
/// newly created empty files when opening fails, and never delete pre-existing
/// files.
#[test]
fn edit_error_paths_name_command_and_never_leave_or_delete_files() {
    let tmp = tempfile::tempdir().unwrap();

    // Outside croft: names itself and creates nothing.
    let out = Command::cargo_bin("croft")
        .unwrap()
        .env_remove("CROFT_VIEW_SOCK")
        .current_dir(tmp.path())
        .args(["edit", "new.txt"])
        .assert()
        .failure()
        .code(1);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(
        stderr.contains("croft edit needs a croft") && !stderr.contains("croft view"),
        "{stderr}"
    );
    assert!(!tmp.path().join("new.txt").exists());

    // Missing parent directory: refused before contacting the socket.
    let sock = tmp.path().join("v.sock");
    let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    let out = Command::cargo_bin("croft")
        .unwrap()
        .env("CROFT_VIEW_SOCK", &sock)
        .current_dir(tmp.path())
        .args(["edit", "no/such/TODO.md"])
        .assert()
        .failure()
        .code(1);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(
        stderr.starts_with("croft edit: ") && stderr.contains("no such directory"),
        "{stderr}"
    );
    assert!(matches!(
        listener.accept(),
        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock
    ));
    assert!(!tmp.path().join("no").exists());

    // Vanished croft: rolls back a newly created file, never touches existing ones.
    let out = Command::cargo_bin("croft")
        .unwrap()
        .env("CROFT_VIEW_SOCK", tmp.path().join("nobody.sock"))
        .current_dir(tmp.path())
        .args(["edit", "new.txt"])
        .assert()
        .failure()
        .code(1);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(
        stderr.contains("croft edit: the croft that opened this pane is gone"),
        "{stderr}"
    );
    assert!(!tmp.path().join("new.txt").exists());

    for (name, body) in [("keep.txt", "keep me"), ("empty.txt", "")] {
        let path = tmp.path().join(name);
        std::fs::write(&path, body).unwrap();
        Command::cargo_bin("croft")
            .unwrap()
            .env("CROFT_VIEW_SOCK", tmp.path().join("nobody.sock"))
            .current_dir(tmp.path())
            .args(["edit", name])
            .assert()
            .failure()
            .code(1);
        assert_eq!(
            std::fs::read_to_string(&path).ok().as_deref(),
            Some(body),
            "{name} must survive a failed open untouched"
        );
    }

    // Running croft refuses the open: also rolls back the newly created file.
    let sock2 = tmp.path().join("v2.sock");
    let listener2 = std::os::unix::net::UnixListener::bind(&sock2).unwrap();
    let server = spawn_view_server(
        listener2,
        &[Some(
            b"{\"status\":\"err\",\"message\":\"cannot open that here\"}\n",
        )],
    );
    let out = Command::cargo_bin("croft")
        .unwrap()
        .env("CROFT_VIEW_SOCK", &sock2)
        .current_dir(tmp.path())
        .args(["edit", "new.txt"])
        .assert()
        .failure()
        .code(1);
    server.join().unwrap();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(
        stderr.contains("croft edit: cannot open that here"),
        "{stderr}"
    );
    assert!(!tmp.path().join("new.txt").exists());
}

/// The text a Rust string literal's body (between its quotes) spells: one
/// pass over its escapes (`\\`, `\"`, `\'`, `\n`, `\r`, `\t`, `\0`,
/// `\xNN`, `\u{...}`), as the compiler reads them.
fn unescape_rust_literal(body: &str) -> String {
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('0') => out.push('\0'),
            Some('x') => {
                let hex: String = chars.by_ref().take(2).collect();
                out.push(char::from(u8::from_str_radix(&hex, 16).unwrap()));
            }
            Some('u') => {
                let hex: String = chars.by_ref().skip(1).take_while(|&c| c != '}').collect();
                out.push(char::from_u32(u32::from_str_radix(&hex, 16).unwrap()).unwrap());
            }
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Every string literal croft hands to `tr` at runtime, read from its own
/// sources, with the file each came from: `tr("…")` calls, and context-menu
/// labels, which `ContextMenu::localize` runs through `tr` wholesale. Test
/// code is skipped: its strings are never shown.
fn strings_croft_translates() -> std::collections::BTreeMap<String, String> {
    let lit = r#""((?:[^"\\]|\\.)*)""#;
    let patterns: Vec<regex::Regex> = [
        format!(r"\btr\(\s*{lit}\s*\)"),
        format!(r"MenuEntry::(?:item|header)\(\s*{lit}"),
        format!(r"MenuEntry::item\(\s*if [^{{]*\{{\s*{lit}\s*\}}\s*else\s*\{{\s*{lit}\s*\}}"),
        format!(r"MenuEntry::Submenu\s*\{{\s*label:\s*(?:String::from\(\s*)?{lit}"),
        format!(r"\(\s*String::from\(\s*{lit}\s*\)\s*,\s*MenuAction::"),
        format!(r"\(\s*{lit}\s*\.(?:to_string|to_owned|into)\(\)\s*,\s*MenuAction::"),
    ]
    .iter()
    .map(|p| regex::Regex::new(p).unwrap())
    .collect();
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut dirs = vec![root.clone()];
    let mut found = std::collections::BTreeMap::new();
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                if !path.ends_with("app/tests") {
                    dirs.push(path);
                }
                continue;
            }
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let text = text
                .find("#[cfg(test)]\nmod tests")
                .map_or(text.as_str(), |i| &text[..i]);
            let file = path.strip_prefix(&root).unwrap().display().to_string();
            for re in &patterns {
                for caps in re.captures_iter(text) {
                    for m in caps.iter().skip(1).flatten() {
                        found.insert(unescape_rust_literal(m.as_str()), file.clone());
                    }
                }
            }
        }
    }
    found
}

/// #849: `croft locale-template` must offer every string croft translates,
/// not only the palette titles and whatever a built-in catalog happens to
/// list. Context-menu labels (Close to the Right, Keep Open, the Customize
/// Layout headers, ...) and `tr("CodeQL")` were missing from every
/// language's template, so no translator could ever reach them.
#[test]
fn locale_template_lists_every_string_croft_translates() {
    let found = strings_croft_translates();
    for known in [
        "Close to the Right",
        "Panel Alignment",
        "CodeQL",
        "Pin",
        "Unpin",
    ] {
        assert!(
            found.contains_key(known),
            "the source scan still sees {known:?}; update it with the code"
        );
    }
    let out = Command::cargo_bin("croft")
        .unwrap()
        .args(["locale-template", "xx"])
        .assert()
        .success();
    let template: std::collections::HashMap<String, String> =
        serde_json::from_slice(&out.get_output().stdout).unwrap();
    let missing: Vec<String> = found
        .iter()
        .filter(|(s, _)| !template.contains_key(*s))
        .map(|(s, file)| format!("{s:?} ({file})"))
        .collect();
    assert!(
        missing.is_empty(),
        "{} string(s) croft translates are missing from the template; add them to \
         i18n::TRANSLATABLE:\n{}",
        missing.len(),
        missing.join("\n")
    );
}

/// A French translation in progress, as `locales/fr.json` under a scratch
/// config directory.
fn config_with_french_started() -> (tempfile::TempDir, std::path::PathBuf) {
    let cfg = tempfile::tempdir().unwrap();
    let file = cfg.path().join("croft/locales/fr.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        &file,
        "{\n  \"File: Save\": \"Enregistrer\",\n  \"View: Toggle Terminal\": \"Afficher le terminal\"\n}\n",
    )
    .unwrap();
    (cfg, file)
}

fn json_object(text: &str) -> serde_json::Map<String, serde_json::Value> {
    serde_json::from_str::<serde_json::Value>(text)
        .unwrap()
        .as_object()
        .unwrap()
        .clone()
}

/// #621, #1148: `locale-template` accepts full `$LANG` locales (`de_DE.UTF-8`),
/// prints and preserves existing translations on `--write`, creates new files
/// under `locales/`, leaves broken JSON untouched, and refuses `--write` for `en`.
#[test]
fn locale_template_seeds_writes_preserves_and_rejects_invalid_targets() {
    // #621: full locale seeds from the built-in German catalog.
    let out = Command::cargo_bin("croft")
        .unwrap()
        .args(["locale-template", "de_DE.UTF-8"])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    let filled = json_object(&stdout)
        .values()
        .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
        .count();
    assert!(filled > 0, "the built-in German entries seed it");
    assert!(stderr.contains("locales/de.json"), "{stderr}");

    // Starting a new translation creates `locales/fr.json`.
    let fresh = tempfile::tempdir().unwrap();
    Command::cargo_bin("croft")
        .unwrap()
        .env("XDG_CONFIG_HOME", fresh.path())
        .args(["locale-template", "fr", "--write"])
        .assert()
        .success();
    let map =
        json_object(&std::fs::read_to_string(fresh.path().join("croft/locales/fr.json")).unwrap());
    assert_eq!(map["File: Save"], "");

    // #1148: printing and `--write` preserve existing translations and add missing keys.
    let (cfg, file) = config_with_french_started();
    let out = Command::cargo_bin("croft")
        .unwrap()
        .env("XDG_CONFIG_HOME", cfg.path())
        .args(["locale-template", "fr"])
        .assert()
        .success();
    let printed = json_object(&String::from_utf8(out.get_output().stdout.clone()).unwrap());
    assert_eq!(printed["File: Save"], "Enregistrer");

    let out = Command::cargo_bin("croft")
        .unwrap()
        .env("XDG_CONFIG_HOME", cfg.path())
        .args(["locale-template", "fr", "--write"])
        .assert()
        .success();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    let map = json_object(&std::fs::read_to_string(&file).unwrap());
    assert_eq!(map["File: Save"], "Enregistrer");
    assert_eq!(map["View: Toggle Terminal"], "Afficher le terminal");
    assert!(map.len() > 2, "missing strings added");
    assert!(stderr.contains("locales/fr.json"), "{stderr}");

    // Corrupted JSON is refused and left untouched.
    let broken = "{\n  \"File: Save\": \"Enregistrer\",\n";
    std::fs::write(&file, broken).unwrap();
    let out = Command::cargo_bin("croft")
        .unwrap()
        .env("XDG_CONFIG_HOME", cfg.path())
        .args(["locale-template", "fr", "--write"])
        .assert()
        .failure()
        .code(1);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), broken);
    assert!(stderr.contains("fr.json"), "{stderr}");

    // English needs no translation file: `--write` refuses and creates nothing.
    let en_cfg = tempfile::tempdir().unwrap();
    Command::cargo_bin("croft")
        .unwrap()
        .env("XDG_CONFIG_HOME", en_cfg.path())
        .args(["locale-template", "en", "--write"])
        .assert()
        .failure()
        .code(1);
    assert!(!en_cfg.path().join("croft/locales").exists());
}

/// #1179: `import-vscode` with a closed stdout writes config and keybindings
/// without panicking, and still reports write failures on stderr.
#[cfg(unix)]
#[test]
fn import_vscode_handles_closed_stdout_for_success_and_write_failure() {
    use std::os::unix::process::ExitStatusExt;
    let cfg = tempfile::tempdir().unwrap();
    let from = tempfile::tempdir().unwrap();
    std::fs::write(
        from.path().join("settings.json"),
        r#"{ "editor.formatOnSave": true }"#,
    )
    .unwrap();
    std::fs::write(
        from.path().join("keybindings.json"),
        r#"[{ "key": "ctrl+s", "command": "workbench.action.files.save" }]"#,
    )
    .unwrap();

    let mut child = std::process::Command::new(croft_bin())
        .args(["import-vscode", "--from"])
        .arg(from.path())
        .env("XDG_CONFIG_HOME", cfg.path())
        .current_dir(cfg.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() || out.status.signal() == Some(13),
        "closed pipe ends croft quietly, not with {:?}: {stderr}",
        out.status
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
    let config = std::fs::read_to_string(cfg.path().join("croft/config.json")).unwrap();
    assert!(config.contains("format_on_save"), "{config}");
    assert!(cfg.path().join("croft/keybindings.json").is_file());

    // Blocked XDG_CONFIG_HOME reports the failure on stderr even with stdout closed.
    let blocked = cfg.path().join("not-a-dir");
    std::fs::write(&blocked, "").unwrap();
    let mut child = std::process::Command::new(croft_bin())
        .args(["import-vscode", "--from"])
        .arg(from.path())
        .env("XDG_CONFIG_HOME", &blocked)
        .current_dir(cfg.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{:?}", out.status);
    assert!(stderr.contains("not-a-dir"), "failure reported: {stderr}");
}

/// The real binary on a pty with `HOME` at `dir`, for tests that type raw
/// terminal bytes at croft and read back what it did. Killed on drop.
#[cfg(unix)]
struct PtyCroft {
    child: std::process::Child,
    pty: std::mem::ManuallyDrop<std::fs::File>,
}

#[cfg(unix)]
impl PtyCroft {
    fn spawn(dir: &std::path::Path, args: &[&str]) -> Self {
        Self::spawn_with(dir, args, |_| {})
    }

    /// `spawn`, with `adjust` handed croft's command last, to change what it
    /// starts with (its environment) before it starts.
    fn spawn_with(
        dir: &std::path::Path,
        args: &[&str],
        adjust: impl FnOnce(&mut std::process::Command),
    ) -> Self {
        use std::os::fd::{FromRawFd, OwnedFd};
        use std::os::unix::process::CommandExt;

        let (mut master, mut slave) = (0, 0);
        let mut ws = libc::winsize {
            ws_row: 40,
            ws_col: 140,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        assert_eq!(
            unsafe {
                libc::openpty(
                    &mut master,
                    &mut slave,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &raw mut ws,
                )
            },
            0
        );
        // Neither end may leak into croft or what it starts: a leaked master
        // keeps the terminal open after the test closes it, and macOS then
        // holds a killed croft in its exit until its output is read.
        for fd in [master, slave] {
            assert_ne!(
                unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
                -1
            );
        }
        let slave = unsafe { OwnedFd::from_raw_fd(slave) };
        let mut cmd = std::process::Command::new(croft_bin());
        cmd.args(args)
            .current_dir(dir)
            .env("HOME", dir)
            .env("TERM", "xterm-256color")
            .env_remove("TERM_PROGRAM")
            .env_remove("TMUX")
            .stdin(slave.try_clone().unwrap())
            .stdout(slave.try_clone().unwrap())
            .stderr(slave.try_clone().unwrap());
        adjust(&mut cmd);
        // A child that cannot take the pty as its controlling terminal
        // fails to spawn here, rather than running detached from it.
        unsafe {
            cmd.pre_exec(|| {
                if libc::setsid() == -1 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = cmd.spawn().unwrap();
        drop(slave);
        unsafe {
            let flags = libc::fcntl(master, libc::F_GETFL);
            libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK);
        }
        let pty = unsafe { std::fs::File::from_raw_fd(master) };
        Self {
            child,
            pty: std::mem::ManuallyDrop::new(pty),
        }
    }

    /// What croft writes until `done` holds, checked on everything read so
    /// far after every read, or until `limit` (a bound for a slow machine,
    /// not a wait: a passing run returns as soon as `done` does). The end of
    /// the terminal (croft exited) stops the read; any other read error
    /// fails the test rather than passing for the end.
    fn read_until(
        &mut self,
        limit: std::time::Duration,
        mut done: impl FnMut(&str) -> bool,
    ) -> String {
        use std::io::Read;
        let mut out = String::new();
        let mut buf = [0u8; 1 << 16];
        let end = std::time::Instant::now() + limit;
        while !done(&out) && std::time::Instant::now() < end {
            match self.pty.read(&mut buf) {
                Ok(0) => break,
                Ok(k) => out.push_str(&String::from_utf8_lossy(&buf[..k])),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10))
                }
                // Linux reports the slave side closing as EIO.
                Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
                Err(e) => panic!("reading croft's terminal: {e}"),
            }
        }
        out
    }

    /// Type `bytes` as the terminal would send them.
    fn send(&mut self, bytes: &[u8]) {
        use std::io::Write;
        self.pty.write_all(bytes).unwrap();
    }
}

/// How long a PTY test waits for croft to show what it is waiting for.
#[cfg(unix)]
const PTY_LIMIT: std::time::Duration = std::time::Duration::from_secs(20);

#[cfg(unix)]
impl Drop for PtyCroft {
    fn drop(&mut self) {
        let _ = self.child.kill();
        // macOS holds a killed process in its exit while output it wrote
        // sits unread on its terminal, so the terminal closes before the
        // wait. The kill comes first, so croft never sees the hangup.
        unsafe { std::mem::ManuallyDrop::drop(&mut self.pty) };
        let _ = self.child.wait();
    }
}

/// `base`, what a wait costs on a quiet machine, stretched for the load this
/// one is under. The rule is `src/test_budget.rs`'s, which this test binary
/// cannot reach: x2, then x(the harness's threads + the load average) / CPUs,
/// held between 2 and 4.
#[cfg(unix)]
fn spawn_budget(base: std::time::Duration) -> std::time::Duration {
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
    // The flag wins over the variable, the last flag over the rest, as in
    // libtest itself.
    let mut threads = std::env::var("RUST_TEST_THREADS").ok();
    let mut args = std::env::args();
    while let Some(arg) = args.next() {
        if let Some(n) = arg.strip_prefix("--test-threads=") {
            threads = Some(n.to_string());
        } else if arg == "--test-threads" {
            threads = args.next();
        }
    }
    let threads = threads
        .and_then(|n| n.parse::<u32>().ok())
        .map_or(cpus, f64::from);
    let mut load = [0f64; 1];
    // SAFETY: asked for one sample, getloadavg writes at most one.
    let load = match unsafe { libc::getloadavg(load.as_mut_ptr(), 1) } {
        1 => load[0],
        _ => 0.0,
    };
    base * 2 * ((threads + load) / cpus).ceil().clamp(2.0, 4.0) as u32
}

/// #682 end to end: croft over a pty with an image protocol on (iTerm2's,
/// forced) must not stream images on every keystroke. Before the fix, 20
/// keystrokes in a file cost about 175 KB of escape output (the minimap and
/// chrome images re-sent each frame); now they cost a few KB. The budget
/// sits between the two so a regression fails loudly without being flaky.
#[cfg(unix)]
#[test]
fn typing_with_images_on_does_not_stream_images_per_keystroke() {
    use std::io::{Read, Write};
    use std::os::fd::{FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    use std::time::{Duration, Instant};

    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("a.rs");
    std::fs::write(&file, "fn main() {\n    println!(\"hi\");\n}\n".repeat(300)).unwrap();

    let (mut master, mut slave) = (0, 0);
    let mut ws = libc::winsize {
        ws_row: 50,
        ws_col: 160,
        ws_xpixel: 160 * 9,
        ws_ypixel: 50 * 18,
    };
    assert_eq!(
        unsafe {
            libc::openpty(
                &mut master,
                &mut slave,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut ws,
            )
        },
        0
    );
    for fd in [master, slave] {
        assert_ne!(
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
            -1
        );
    }
    let slave = unsafe { OwnedFd::from_raw_fd(slave) };
    let bin = croft_bin();
    let mut cmd = std::process::Command::new(bin);
    cmd.arg("a.rs")
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("TERM", "xterm-256color")
        .env("TERM_PROGRAM", "iTerm.app")
        .env("CROFT_FORCE_INLINE_IMAGES", "1")
        .stdin(slave.try_clone().unwrap())
        .stdout(slave.try_clone().unwrap())
        .stderr(slave.try_clone().unwrap());
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            libc::ioctl(0, libc::TIOCSCTTY as _, 0);
            Ok(())
        });
    }
    let mut child = cmd.spawn().unwrap();
    drop(slave);
    unsafe {
        let flags = libc::fcntl(master, libc::F_GETFL);
        libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK);
    }
    let mut pty = unsafe { std::fs::File::from_raw_fd(master) };
    let mut tty = pty.try_clone().unwrap();
    let mut drain = |for_: Duration| {
        let mut n = 0usize;
        let mut buf = [0u8; 1 << 16];
        let end = Instant::now() + for_;
        while Instant::now() < end {
            match pty.read(&mut buf) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(_) => break,
            }
        }
        n
    };
    let started = drain(Duration::from_secs(8));
    assert!(started > 1000, "croft drew nothing ({started} bytes)");
    tty.write_all(b"\x1b").unwrap();
    drain(Duration::from_secs(2));
    let mut typed = 0;
    for _ in 0..20 {
        tty.write_all(b"x").unwrap();
        typed += drain(Duration::from_millis(80));
    }
    typed += drain(Duration::from_secs(1));
    let _ = child.kill();
    drop((pty, tty));
    let _ = child.wait();
    assert!(
        typed < 30_000,
        "20 keystrokes wrote {typed} bytes: images are being re-sent per frame"
    );
}

/// Whether a hot-exit backup under `dir` holds `text`.
#[cfg(unix)]
fn a_backup_holds(dir: &std::path::Path, text: &str) -> bool {
    let Ok(workspaces) = std::fs::read_dir(dir) else {
        return false;
    };
    workspaces
        .flatten()
        .filter_map(|ws| std::fs::read_dir(ws.path()).ok())
        .flat_map(|files| files.map_while(Result::ok))
        .filter(|f| f.path().extension().is_some_and(|x| x == "json"))
        .any(|f| std::fs::read_to_string(f.path()).is_ok_and(|t| t.contains(text)))
}

/// #862 hot exit end to end, on the real binary: croft killed (SIGKILL, so
/// no quit runs, as in an OOM kill) a few seconds after an edit it never
/// saved brings the edit back on the next launch of the workspace, as an
/// unsaved tab, and the file itself is untouched. Before hot exit the text
/// was gone.
#[cfg(unix)]
#[test]
fn unsaved_edits_survive_a_kill_and_come_back_on_the_next_launch() {
    use std::time::{Duration, Instant};

    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("a.txt");
    std::fs::write(&file, "alpha\n").unwrap();
    // In the state directory, not the cache that cleaners delete (#1578).
    let backups = home.path().join(".local/state/croft/hot-exit");
    let mut croft = PtyCroft::spawn_with(home.path(), &["a.txt"], |cmd| {
        cmd.env_remove("XDG_STATE_HOME");
    });
    let started = croft.read_until(PTY_LIMIT, |out| out.contains("alpha"));
    assert!(
        started.contains("alpha"),
        "croft never drew a.txt: {started:?}"
    );
    croft.send(b"\x1b");
    croft.read_until(Duration::from_millis(300), |_| false);
    croft.send(b"HOTEXIT");
    let end = Instant::now() + PTY_LIMIT;
    while !a_backup_holds(&backups, "HOTEXIT") && Instant::now() < end {
        croft.read_until(Duration::from_millis(100), |_| false);
    }
    assert!(
        a_backup_holds(&backups, "HOTEXIT"),
        "a backup holds the edit"
    );
    drop(croft);
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "alpha\n",
        "never saved"
    );

    let mut croft = PtyCroft::spawn_with(home.path(), &[], |cmd| {
        cmd.env_remove("XDG_STATE_HOME");
    });
    let drawn = croft.read_until(PTY_LIMIT, |out| {
        out.contains("HOTEXITalpha") && out.contains("restored 1 unsaved tab")
    });
    drop(croft);
    assert!(
        drawn.contains("HOTEXITalpha"),
        "the unsaved edit is back on the next launch"
    );
    assert!(
        drawn.contains("restored 1 unsaved tab"),
        "and croft says so"
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "alpha\n");
}

/// #3303: the last key typed before the terminal closes is kept, even when a
/// resize comes with it, which has crossterm leave the key unread. That took
/// about one try in eight, hence the many.
#[cfg(unix)]
#[test]
fn the_last_key_before_the_terminal_closes_is_kept() {
    use std::os::fd::AsRawFd;
    use std::time::Duration;

    fn one_try() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("a.txt"), "alpha\n").unwrap();
        let mut croft = PtyCroft::spawn_with(home.path(), &["a.txt"], |cmd| {
            cmd.env_remove("XDG_STATE_HOME");
        });
        let started = croft.read_until(PTY_LIMIT, |out| out.contains("alpha"));
        assert!(started.contains("alpha"), "never drew a.txt: {started:?}");
        croft.send(b"\x1b");
        croft.read_until(Duration::from_millis(300), |_| false);
        croft.send(b"LASTKE");
        croft.read_until(PTY_LIMIT, |out| out.contains('E'));
        croft.read_until(Duration::from_millis(200), |_| false);

        let size = libc::winsize {
            ws_row: 41,
            ws_col: 141,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let fd = croft.pty.as_raw_fd();
        assert_eq!(
            unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &raw const size) },
            0
        );
        croft.send(b"Y");
        let pid = libc::pid_t::try_from(croft.child.id()).unwrap();
        // Ghostty sends it until croft is gone.
        for _ in 0..3 {
            assert_eq!(unsafe { libc::kill(pid, libc::SIGHUP) }, 0);
            std::thread::sleep(Duration::from_millis(5));
        }
        // The window is there until croft ends, and answers what it is asked.
        let asked = croft.read_until(PTY_LIMIT, |out| out.contains("\x1b[c"));
        if asked.contains("\x1b[c") {
            croft.send(b"\x1b[?6c");
            croft.read_until(PTY_LIMIT, |_| false);
        }
        assert!(croft.child.wait().unwrap().success());
        let backups = home.path().join(".local/state/croft/hot-exit");
        assert!(a_backup_holds(&backups, "LASTKEY"), "the last key is lost");
    }

    for _ in 0..4 {
        let tries: Vec<_> = (0..4).map(|_| std::thread::spawn(one_try)).collect();
        for one in tries {
            one.join().unwrap();
        }
    }
}

/// #3303: a terminal that is gone from one moment to the next neither hangs
/// croft, whose input then ends without end, nor costs an edit.
#[cfg(unix)]
#[test]
fn a_terminal_that_vanishes_ends_croft_with_its_edits_kept() {
    use std::time::{Duration, Instant};

    for _ in 0..5 {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("a.txt"), "alpha\n").unwrap();
        let mut croft = PtyCroft::spawn_with(home.path(), &["a.txt"], |cmd| {
            cmd.env_remove("XDG_STATE_HOME");
        });
        let started = croft.read_until(PTY_LIMIT, |out| out.contains("alpha"));
        assert!(started.contains("alpha"), "never drew a.txt: {started:?}");
        croft.send(b"\x1b");
        croft.read_until(Duration::from_millis(300), |_| false);
        croft.send(b"GONE");
        croft.read_until(Duration::from_millis(300), |_| false);
        let nothing = std::fs::File::open("/dev/null").unwrap();
        let pty = std::mem::replace(&mut croft.pty, std::mem::ManuallyDrop::new(nothing));
        drop(std::mem::ManuallyDrop::into_inner(pty));

        let end = Instant::now() + PTY_LIMIT;
        while croft.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < end, "croft hangs without its terminal");
            std::thread::sleep(Duration::from_millis(10));
        }
        let backups = home.path().join(".local/state/croft/hot-exit");
        assert!(a_backup_holds(&backups, "GONE"), "the edit is lost");
    }
}

/// The machine stood still for a moment (a laptop's sleep, a paused virtual
/// machine) just as the terminal closed: the signals that waited meanwhile
/// must not end croft before it has kept its edits.
#[cfg(unix)]
#[test]
fn a_machine_that_stood_still_costs_no_edit() {
    use std::time::Duration;

    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("a.txt"), "alpha\n").unwrap();
    let mut croft = PtyCroft::spawn_with(home.path(), &["a.txt"], |cmd| {
        cmd.env_remove("XDG_STATE_HOME");
    });
    let started = croft.read_until(PTY_LIMIT, |out| out.contains("alpha"));
    assert!(started.contains("alpha"), "never drew a.txt: {started:?}");
    croft.send(b"\x1b");
    croft.read_until(Duration::from_millis(300), |_| false);
    croft.send(b"STILL");
    croft.read_until(Duration::from_millis(300), |_| false);

    let pid = libc::pid_t::try_from(croft.child.id()).unwrap();
    let signal = |signal| assert_eq!(unsafe { libc::kill(pid, signal) }, 0);
    signal(libc::SIGHUP);
    std::thread::sleep(Duration::from_millis(1));
    signal(libc::SIGSTOP);
    std::thread::sleep(Duration::from_millis(4200));
    signal(libc::SIGHUP);
    signal(libc::SIGCONT);
    croft.read_until(PTY_LIMIT, |_| false);
    let ended = croft.child.wait().unwrap();
    assert!(ended.success(), "{ended}");
    let backups = home.path().join(".local/state/croft/hot-exit");
    assert!(a_backup_holds(&backups, "STILL"), "the edit is lost");
}

/// A croft that cannot act on being told to end, here for a terminal that
/// takes no more output, is still ended by a later signal.
#[cfg(unix)]
#[test]
fn a_stuck_croft_is_ended_by_a_later_signal() {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::ExitStatusExt;
    use std::time::Duration;

    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("a.txt"), "alpha\n").unwrap();
    let mut croft = PtyCroft::spawn(home.path(), &["a.txt"]);
    let started = croft.read_until(PTY_LIMIT, |out| out.contains("alpha"));
    assert!(started.contains("alpha"), "never drew a.txt: {started:?}");
    // Each resize draws the whole screen again, and nobody reads it.
    for i in 0..60 {
        let size = libc::winsize {
            ws_row: 100 + i % 2,
            ws_col: 300 + i % 2,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let fd = croft.pty.as_raw_fd();
        assert_eq!(
            unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &raw const size) },
            0
        );
        std::thread::sleep(Duration::from_millis(30));
    }
    let pid = libc::pid_t::try_from(croft.child.id()).unwrap();
    assert_eq!(unsafe { libc::kill(pid, libc::SIGHUP) }, 0);
    std::thread::sleep(Duration::from_millis(4200));
    assert!(croft.child.try_wait().unwrap().is_none(), "it wasn't stuck");
    assert_eq!(unsafe { libc::kill(pid, libc::SIGHUP) }, 0);
    // Well past the two seconds it still has. Only then is its output read,
    // which frees a croft that is still there to end on its own, and which
    // macOS needs before a killed process is gone.
    std::thread::sleep(Duration::from_secs(4));
    croft.read_until(PTY_LIMIT, |_| false);
    let ended = croft.child.wait().unwrap();
    assert_eq!(ended.signal(), Some(libc::SIGHUP), "{ended}");
}

/// #857: what croft's key reader makes of the bytes tmux sends for
/// Ctrl+Shift+S. tmux 3.2-3.4 with `extended-keys always` (and any tmux
/// with `extended-keys-format csi-u` for a program that asked) send
/// `CSI 83;6u`, the uppercase letter with the Shift flag: that must read as
/// Ctrl+Shift, the Source Control jump. The negative cases must never gain a
/// Shift: the legacy control byte (what tmux 3.5+ and plain terminals send
/// for both Ctrl+S and Ctrl+Shift+S) and an uppercase S reported without the
/// flag stay Ctrl+S, a save; tmux 3.5's default `CSI 27;6;83~` form is not
/// read as a plain Ctrl+S either.
#[cfg(unix)]
#[test]
fn croft_keys_reads_tmux_ctrl_shift_s_with_the_shift_and_nothing_else_with_one() {
    let home = tempfile::tempdir().unwrap();
    let mut croft = PtyCroft::spawn(home.path(), &["keys"]);
    let banner = croft.read_until(PTY_LIMIT, |out| out.contains("croft keys"));
    assert!(banner.contains("croft keys"), "no banner: {banner:?}");
    let cases: [(&str, &[u8]); 4] = [
        ("tmux CSI u Ctrl+Shift+S", b"\x1b[83;6u"),
        ("legacy Ctrl+S byte", b"\x13"),
        ("uppercase S, Ctrl, no Shift flag", b"\x1b[83;5u"),
        ("tmux 3.5 CSI 27 Ctrl+Shift+S", b"\x1b[27;6;83~"),
    ];
    let mut reports = Vec::new();
    for (i, (name, bytes)) in cases.iter().enumerate() {
        let marker = format!("code=Char('{i}')");
        croft.send(bytes);
        croft.send(format!("{i}").as_bytes());
        let seen = croft.read_until(PTY_LIMIT, |out| out.contains(&marker));
        let lines: Vec<String> = seen
            .lines()
            .filter(|l| l.contains("code="))
            .take_while(|l| !l.contains(&marker))
            .map(|l| l.split("  code=").nth(1).unwrap_or(l).trim().to_string())
            .collect();
        assert!(seen.contains(&marker), "{name}: marker lost in {seen:?}");
        reports.push((*name, lines));
    }
    let [csi_u, legacy, no_flag, csi_27] = reports.try_into().unwrap();
    assert_eq!(
        csi_u.1,
        ["Char('S')  modifiers=[CONTROL + SHIFT]  kitty=true"],
        "{}",
        csi_u.0
    );
    assert_eq!(
        legacy.1,
        ["Char('s')  modifiers=[CONTROL]  kitty=true"],
        "{}",
        legacy.0
    );
    assert_eq!(
        no_flag.1,
        ["Char('S')  modifiers=[CONTROL]  kitty=true"],
        "{}",
        no_flag.0
    );
    assert!(
        csi_27
            .1
            .iter()
            .all(|l| !l.ends_with("modifiers=[CONTROL]  kitty=true")),
        "{}: {:?}",
        csi_27.0,
        csi_27.1
    );
}

/// #857 end to end on the real binary: with a file edited in the editor, the
/// bytes tmux sends for Ctrl+Shift+S (`CSI 83;6u`) jump to Source Control
/// and leave the file unsaved; before the fix they saved it. The legacy
/// Ctrl+S byte, which carries no Shift, still saves.
#[cfg(unix)]
#[test]
fn ctrl_shift_s_as_tmux_sends_it_does_not_save_while_ctrl_s_does() {
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("a.txt");
    std::fs::write(&file, "alpha\n").unwrap();
    let mut croft = PtyCroft::spawn(home.path(), &["a.txt"]);
    let saved = |want: &str| std::fs::read_to_string(&file).unwrap() == want;
    let started = croft.read_until(PTY_LIMIT, |out| out.contains("alpha"));
    assert!(
        started.contains("alpha"),
        "croft never drew a.txt: {started:?}"
    );
    croft.send(b"\x1b");
    croft.read_until(std::time::Duration::from_millis(300), |_| false);
    croft.send(b"x");
    croft.send(b"\x13");
    croft.read_until(PTY_LIMIT, |_| saved("xalpha\n"));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "xalpha\n",
        "setup: the typed x lands in a.txt and Ctrl+S saves it"
    );
    croft.send(b"y");
    croft.send(b"\x1b[83;6u");
    let drawn = croft.read_until(PTY_LIMIT, |out| out.contains("SOURCE CONTROL"));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "xalpha\n",
        "Ctrl+Shift+S with the Shift reported must not save"
    );
    assert!(
        drawn.contains("SOURCE CONTROL"),
        "Ctrl+Shift+S opens Source Control"
    );
}

/// The step labels of a startup trace (`src/startup_trace.rs`), in the order
/// croft marked them: the table under its `at step cpu step` header, each
/// line three numbers and then the label, up to the blank line after it.
#[cfg(unix)]
fn traced_steps(trace: &str) -> Vec<String> {
    trace
        .lines()
        .skip_while(|line| !line.split_whitespace().eq(["at", "step", "cpu", "step"]))
        .skip(1)
        .take_while(|line| !line.trim().is_empty())
        .map(|line| {
            line.split_whitespace()
                .skip(3)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

/// Tenet 1 on the real binary: the steps croft takes before its first frame,
/// as its startup trace records them, are exactly the ones listed here and
/// in this order. Order and membership only: how long a step takes varies
/// with the machine, so no duration is checked.
#[cfg(unix)]
#[test]
fn the_steps_before_the_first_frame_are_exactly_the_known_ones_in_order() {
    const BEFORE_FIRST_FRAME: &[&str] = &[
        "PATH ready",
        "background work started",
        "settings, keymap and matchers loaded",
        "sockets bound",
        "terminal shell spawned",
        "file watcher started",
        "test runner started",
        "macros loaded",
        "settings watcher set up",
        "snippets loaded",
        "refused remote hosts read",
        "language server manager built",
        "command history read",
        "triggers loaded",
        "agents loaded",
        "sticky notes read",
        "editor state built",
        "editor built",
        "session restored",
        "host terminal answered",
        "screen set up",
        "file changes read",
        "background results collected",
        "agents, ports and collaborators polled",
        "terminal panes and saves ticked",
        "highlights and pictures polled",
        "watchers and dialogs polled",
        "language servers synced",
        "lint, gutters and blame synced",
        "outline and Explorer views synced",
        "language server replies read",
        "debugger and tests polled",
        "AI tools polled",
        "loop work done",
        "activity bar drawn",
        "side bar drawn",
        "editor drawn",
        "panel drawn",
        "status bar and popups drawn",
        "frame drawn",
    ];
    let tmp = tempfile::tempdir().unwrap();
    let (home, workspace) = (tmp.path().join("home"), tmp.path().join("workspace"));
    for dir in [&home, &workspace] {
        std::fs::create_dir(dir).unwrap();
    }
    let trace = tmp.path().join("startup-trace.txt");
    let mut croft = PtyCroft::spawn_with(&workspace, &[], |cmd| {
        cmd.env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("TERM", "xterm-256color")
            .env("SHELL", "/bin/sh")
            .env("CROFT_STARTUP_TRACE", &trace);
    });
    let written = || {
        std::fs::read_to_string(&trace)
            .ok()
            .filter(|t| t.contains("\nFirst frame ") && t.ends_with(".\n"))
    };
    let budget = spawn_budget(std::time::Duration::from_secs(5));
    let screen = croft.read_until(budget, |_| written().is_some());
    let text = written().unwrap_or_else(|| {
        panic!("croft wrote no startup trace within {budget:?}; its terminal showed {screen:?}")
    });
    let steps = traced_steps(&text);
    let first_frame = steps
        .iter()
        .position(|step| step == "first frame on screen")
        .unwrap_or_else(|| panic!("the trace has no first frame:\n{text}"));
    assert_eq!(&steps[..first_frame], BEFORE_FIRST_FRAME, "{text}");
}

/// `croft edit --sequence-editor`, as git runs it from `GIT_SEQUENCE_EDITOR`,
/// with git's own editor set to `editor` and no git config in the way.
fn sequence_editor_command(dir: &std::path::Path, editor: &str) -> Command {
    let no_config = dir.join("empty.gitconfig");
    std::fs::write(&no_config, "").unwrap();
    let mut cmd = Command::cargo_bin("croft").unwrap();
    cmd.env("GIT_EDITOR", editor)
        .env("GIT_CONFIG_GLOBAL", &no_config)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .current_dir(dir);
    cmd
}

/// #1452: `--sequence-editor` falls back to git's editor when croft is gone or
/// `CROFT_VIEW_SOCK` is unset, propagates the fallback editor's exit code, and
/// fails cleanly when git itself names no editor.
#[test]
fn sequence_editor_falls_back_to_gits_editor_when_croft_is_absent() {
    let tmp = tempfile::tempdir().unwrap();
    let plan = tmp.path().join("git-rebase-todo");

    // Stale socket falls back to `GIT_EDITOR` and says which editor ran.
    std::fs::write(&plan, "pick 1234567 one\n").unwrap();
    let out = sequence_editor_command(tmp.path(), "echo edited >>")
        .env("CROFT_VIEW_SOCK", tmp.path().join("nobody.sock"))
        .args(["edit", "--wait", "--sequence-editor", "git-rebase-todo"])
        .assert()
        .success();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(
        stderr.contains("croft is not running; using echo edited >>"),
        "{stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&plan).unwrap(),
        "pick 1234567 one\nedited\n"
    );

    // Unset `CROFT_VIEW_SOCK` also falls back.
    std::fs::write(&plan, "pick 1234567 one\n").unwrap();
    sequence_editor_command(tmp.path(), "echo edited >>")
        .env_remove("CROFT_VIEW_SOCK")
        .args(["edit", "--wait", "--sequence-editor", "git-rebase-todo"])
        .assert()
        .success();
    assert!(
        std::fs::read_to_string(&plan)
            .unwrap()
            .ends_with("edited\n")
    );

    // Failing fallback editor returns its own exit status.
    std::fs::write(&plan, "pick 1234567 one\n").unwrap();
    let out = sequence_editor_command(tmp.path(), "exit 3;")
        .env("CROFT_VIEW_SOCK", tmp.path().join("nobody.sock"))
        .args(["edit", "--wait", "--sequence-editor", "git-rebase-todo"])
        .assert()
        .failure()
        .code(3);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("using exit 3;"), "{stderr}");

    // No git editor on a dumb terminal fails rather than inventing `vi`.
    let out = sequence_editor_command(tmp.path(), "unused")
        .env_remove("GIT_EDITOR")
        .env_remove("VISUAL")
        .env_remove("EDITOR")
        .env("TERM", "dumb")
        .env("CROFT_VIEW_SOCK", tmp.path().join("nobody.sock"))
        .args(["edit", "--wait", "--sequence-editor", "git-rebase-todo"])
        .assert()
        .failure()
        .code(1);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(!stderr.contains("using"), "{stderr}");
    assert!(
        stderr.contains("the croft that opened this pane is gone"),
        "{stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(&plan).unwrap(),
        "pick 1234567 one\n"
    );
}

/// #1452 negative: plain `croft edit` never falls back to git's editor, and a
/// live croft keeps ownership of the plan whether it accepts, refuses, or
/// closes without replying.
#[test]
fn sequence_editor_does_not_fall_back_for_plain_edit_or_live_croft() {
    let tmp = tempfile::tempdir().unwrap();

    // Plain `croft edit --wait` without `--sequence-editor` fails against a gone croft.
    let notes = tmp.path().join("notes.txt");
    std::fs::write(&notes, "keep\n").unwrap();
    let out = sequence_editor_command(tmp.path(), "echo edited >>")
        .env("CROFT_VIEW_SOCK", tmp.path().join("nobody.sock"))
        .args(["edit", "--wait", "notes.txt"])
        .assert()
        .failure()
        .code(1);
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(
        stderr.contains("the croft that opened this pane is gone"),
        "{stderr}"
    );
    assert_eq!(std::fs::read_to_string(&notes).unwrap(), "keep\n");

    let plan = tmp.path().join("git-rebase-todo");
    std::fs::write(&plan, "pick 1234567 one\n").unwrap();

    // Live croft accepts and closes: succeeds without running git's editor.
    let sock_ok = tmp.path().join("ok.sock");
    let server = spawn_view_server(
        std::os::unix::net::UnixListener::bind(&sock_ok).unwrap(),
        &[
            Some(b"{\"status\":\"ok\"}\n"),
            Some(b"{\"status\":\"err\",\"message\":\"closed\"}\n"),
        ],
    );
    let out = sequence_editor_command(tmp.path(), "echo edited >>")
        .env("CROFT_VIEW_SOCK", &sock_ok)
        .args(["edit", "--wait", "--sequence-editor", "git-rebase-todo"])
        .assert()
        .success();
    server.join().unwrap();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(!stderr.contains("not running"), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(&plan).unwrap(),
        "pick 1234567 one\n"
    );

    // Live croft refuses: refusal stands, git's editor does not run.
    let sock_err = tmp.path().join("err.sock");
    let server = spawn_view_server(
        std::os::unix::net::UnixListener::bind(&sock_err).unwrap(),
        &[Some(
            b"{\"status\":\"err\",\"message\":\"cannot open that here\"}\n",
        )],
    );
    let out = sequence_editor_command(tmp.path(), "echo edited >>")
        .env("CROFT_VIEW_SOCK", &sock_err)
        .args(["edit", "--wait", "--sequence-editor", "git-rebase-todo"])
        .assert()
        .failure()
        .code(1);
    server.join().unwrap();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("cannot open that here"), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(&plan).unwrap(),
        "pick 1234567 one\n"
    );

    // Live croft disconnects without replying: must not invoke git's editor.
    let sock_eof = tmp.path().join("eof.sock");
    let server = spawn_view_server(
        std::os::unix::net::UnixListener::bind(&sock_eof).unwrap(),
        &[None],
    );
    let out = sequence_editor_command(tmp.path(), "echo edited >>")
        .env("CROFT_VIEW_SOCK", &sock_eof)
        .args(["edit", "--wait", "--sequence-editor", "git-rebase-todo"])
        .assert()
        .failure()
        .code(1);
    server.join().unwrap();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(!stderr.contains("not running"), "{stderr}");
    assert_eq!(
        std::fs::read_to_string(&plan).unwrap(),
        "pick 1234567 one\n"
    );
}

/// #1904: on Linux, `setup-ghostty` writes the Linux Ghostty config (never a
/// macOS Library path) and preserves existing lines; off macOS and Linux it
/// refuses and writes nothing (#1439).
#[cfg(target_os = "linux")]
#[test]
fn setup_ghostty_on_linux_writes_xdg_config_and_preserves_existing_lines() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join(".config/ghostty/config.ghostty");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "font-size = 14\n").unwrap();
    let out = Command::cargo_bin("croft")
        .unwrap()
        .args(["setup-ghostty", "-y"])
        .env("HOME", home.path())
        .env_remove("XDG_CONFIG_HOME")
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    assert!(stdout.contains("Ctrl+Shift+,"), "stdout was: {stdout}");
    assert!(!home.path().join("Library").exists());
    let written = std::fs::read_to_string(&config).unwrap();
    assert!(written.starts_with("font-size = 14\n"), "{written}");
    assert!(written.contains("keybind = ctrl+shift+"), "{written}");
}

/// #1439: off macOS and Linux, `setup-ghostty` refuses instead of writing a
/// path Ghostty never reads there and reporting success.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
#[test]
fn setup_ghostty_refuses_off_macos_and_writes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let config = home.path().join(".config/ghostty/config.ghostty");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "font-size = 14\n").unwrap();
    let out = Command::cargo_bin("croft")
        .unwrap()
        .args(["setup-ghostty", "-y"])
        .env("HOME", home.path())
        .env_remove("XDG_CONFIG_HOME")
        .assert()
        .failure();
    let stderr = String::from_utf8(out.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("macOS and Linux"), "stderr was: {stderr}");
    assert!(!home.path().join("Library").exists());
    assert_eq!(
        std::fs::read_to_string(&config).unwrap(),
        "font-size = 14\n"
    );
}

/// The pair record lives in the state directory, and one an older croft left
/// in the cache's sessions folder moves over on the next `croft pair`.
#[test]
fn pair_record_moves_from_the_cache_to_the_state_directory() {
    // A SHORT home, as above: the relay socket lives under it.
    let home = tempfile::Builder::new()
        .prefix("h")
        .tempdir_in("/tmp")
        .unwrap();
    let ws = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        Command::cargo_bin("croft")
            .unwrap()
            .args(args)
            .arg("--workspace")
            .arg(ws.path())
            .env("HOME", home.path())
            .env_remove("XDG_STATE_HOME")
            .assert()
            .success();
    };
    run(&[
        "pair",
        "--provider",
        "local",
        "--model",
        "m",
        "--base-url",
        "http://localhost:9999",
        "--api",
        "openai",
        "--max-tokens",
        "16000",
    ]);
    let state = home.path().join(".local/state/croft/pair");
    let file = std::fs::read_dir(&state)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().ends_with(".pair.json"))
        .expect("the record is in the state directory");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(
        text.contains("\"api\":\"openai\"") && text.contains("16000"),
        "{text}"
    );
    // Park it where an older croft kept it, then re-run: it comes back.
    let legacy_dir = home.path().join(".cache/croft/sessions");
    std::fs::create_dir_all(&legacy_dir).unwrap();
    let legacy = legacy_dir.join(file.file_name().unwrap());
    std::fs::rename(&file, &legacy).unwrap();
    run(&["pair", "--off"]);
    assert!(
        file.exists(),
        "the record moved back to the state directory"
    );
    assert!(!legacy.exists(), "the cache copy is gone");
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("http://localhost:9999") && text.contains("\"api\":\"openai\""));
    reap_pair_relays(home.path());
}

fn chart_options(args: &[&str], input: &str) -> Vec<serde_json::Value> {
    let out = Command::cargo_bin("croft")
        .unwrap()
        .args(["plot", "--print-option"])
        .args(args)
        .write_stdin(input.as_bytes().to_vec())
        .assert()
        .success();
    std::str::from_utf8(&out.get_output().stdout)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn plot_exporter(dir: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let tg = dir.join("tg");
    image::RgbImage::from_pixel(320, 160, image::Rgb([45, 88, 128]))
        .save(dir.join("sample.png"))
        .unwrap();
    std::fs::write(
        &tg,
        r#"#!/usr/bin/env python3
import json,os,pathlib,sys
root = pathlib.Path(__file__).parent
args = sys.argv[1:]
spec = json.load(sys.stdin)
(root/'trace').write_text(json.dumps([args,spec]))
mode = os.environ.get('TEST_TG_PNG')
if mode == 'fail':
    print('private chart data',file=sys.stderr)
    sys.exit(3)
if mode == 'race': (root/'result.png').write_bytes(b'keep me')
png = (root/'sample.png').read_bytes()
if mode == 'invalid': png = png[:32]
if mode == 'incomplete': png = png[:-12]
if mode == 'trailing': png += b'unexpected output'
if mode == 'oversize': png = b'x' * (2 * 1024 * 1024)
assert args[args.index('--output')+1] == '/dev/stdout'
sys.stdout.buffer.write(png)
"#,
    )
    .unwrap();
    std::fs::set_permissions(&tg, std::fs::Permissions::from_mode(0o700)).unwrap();
    tg
}

#[test]
fn plot_export_creates_a_private_png_or_writes_to_a_pipe_without_opening_a_split() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let tg = plot_exporter(root);
    let expected = std::fs::read(root.join("sample.png")).unwrap();
    for destination in ["result.png", "-"] {
        let result = Command::cargo_bin("croft")
            .unwrap()
            .current_dir(root)
            .env("CROFT_TG", &tg)
            .env("CROFT_VIEW_SOCK", root.join("absent"))
            .args([
                "plot",
                "--x",
                "Day",
                "--viewport",
                "320x160",
                "--renderer",
                "svg",
                "-o",
                destination,
            ])
            .write_stdin("Day,Online,Store\nMon,11,18\nTue,19,22\n")
            .assert()
            .success();
        if destination == "-" {
            assert_eq!(result.get_output().stdout, expected);
        } else {
            let file = root.join(destination);
            assert!(result.get_output().stdout.is_empty());
            assert_eq!(std::fs::read(&file).unwrap(), expected);
            assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        }
        let trace: serde_json::Value =
            serde_json::from_slice(&std::fs::read(root.join("trace")).unwrap()).unwrap();
        assert!(trace[1].get("toolbox").is_none());
        assert!(trace[1].get("dataZoom").is_none());
        assert_eq!(trace[1]["series"][1]["data"], serde_json::json!([18., 22.]));
        let args = trace[0].as_array().unwrap();
        for word in ["chart", "--output", "320x160", "svg"] {
            assert!(args.contains(&serde_json::json!(word)), "{args:?}");
        }
        assert!(!args.contains(&serde_json::json!("result.png")));
    }
}

#[test]
fn plot_export_uses_a_still_color_key_for_heatmaps() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    Command::cargo_bin("croft")
        .unwrap()
        .env("CROFT_TG", plot_exporter(root))
        .args([
            "plot",
            "--type",
            "heatmap",
            "--x",
            "Day",
            "-o",
            "-",
            "--viewport",
            "320x160",
        ])
        .write_stdin("Day,Online,Store\nMon,11,18\nTue,19,22\n")
        .assert()
        .success();
    let trace: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("trace")).unwrap()).unwrap();
    assert_eq!(trace[1]["visualMap"]["calculable"], false);
    assert_eq!(
        trace[1]["visualMap"]["text"],
        serde_json::json!(["22", "11"])
    );
    assert!(trace[1].get("dataZoom").is_none());
}

#[test]
fn plot_export_preserves_custom_echarts_options() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let option = serde_json::json!({"series":{"type":"line","data":[1,4]},"toolbox":{"show":true},"dataZoom":[{"start":50}]});
    Command::cargo_bin("croft")
        .unwrap()
        .env("CROFT_TG", plot_exporter(root))
        .args([
            "plot",
            "--type",
            "echarts",
            "-o",
            "-",
            "--viewport",
            "320x160",
        ])
        .write_stdin(option.to_string())
        .assert()
        .success();
    let trace: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("trace")).unwrap()).unwrap();
    assert_eq!(trace[1], option);
}

#[test]
fn plot_export_refuses_conflicts_and_unsafe_sizes_before_launching_tg() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let tg = plot_exporter(root);
    for flags in [
        &["--live"][..],
        &["--interactive"],
        &["--text"],
        &["--print-option"],
        &["--width", "80"],
        &["--height", "40"],
        &["--viewport", "0x0"],
        &["--viewport", "4096x4096"],
        &["--viewport", "1280x"],
        &["--viewport", "6000x240"],
        &["--renderer", "unknown"],
    ] {
        let result = Command::cargo_bin("croft")
            .unwrap()
            .current_dir(root)
            .env("CROFT_TG", &tg)
            .args(["plot", "--output", "result.png"])
            .args(flags)
            .write_stdin("2\n5\n7\n")
            .assert()
            .failure();
        let error = String::from_utf8_lossy(&result.get_output().stderr);
        assert_eq!(result.get_output().status.code(), Some(2), "{flags:?}");
        assert!(
            error.contains("cannot be used with") || error.contains("invalid value"),
            "{flags:?}: {error}"
        );
    }
    assert!(!root.join("trace").exists());
    assert!(!root.join("result.png").exists());
}

#[test]
fn plot_export_checks_the_png_and_never_replaces_a_destination() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let tg = plot_exporter(root);
    let file = root.join("result.png");
    let export = |mode: &str| {
        let size = if mode == "wrong" {
            "640x320"
        } else {
            "320x160"
        };
        let result = Command::cargo_bin("croft")
            .unwrap()
            .env("CROFT_TG", &tg)
            .env("TEST_TG_PNG", mode)
            .current_dir(root)
            .args([
                "plot",
                "--type",
                "bar",
                "--output",
                "result.png",
                "--viewport",
                size,
            ])
            .write_stdin("1\n2\n")
            .output()
            .unwrap();
        assert!(!result.status.success(), "Accepted {mode}");
        assert!(result.stdout.is_empty());
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(!error.contains("private chart data"));
        if matches!(mode, "incomplete" | "trailing") {
            assert!(error.contains("Incomplete PNG"), "{mode}: {error}");
        }
    };
    for mode in [
        "invalid",
        "fail",
        "wrong",
        "oversize",
        "incomplete",
        "trailing",
    ] {
        export(mode);
        assert!(
            root.join("trace").exists(),
            "{mode} did not exercise the renderer"
        );
        std::fs::remove_file(root.join("trace")).unwrap();
        assert!(!file.exists());
    }
    export("race");
    assert_eq!(std::fs::read(&file).unwrap(), b"keep me");
    std::fs::remove_file(root.join("trace")).unwrap();
    export("existing");
    assert_eq!(std::fs::read(&file).unwrap(), b"keep me");
    std::fs::remove_file(&file).unwrap();
    symlink("absent.png", &file).unwrap();
    export("symlink");
    assert!(file.is_symlink());
    assert!(!root.join("absent.png").exists());
    assert!(!root.join("trace").exists());
}

#[test]
fn interactive_plot_line_heatmap_and_candlestick_export_real_options() {
    let csv = "day,one,two\nMon,1,3\nTue,2,4\n";
    let line = &chart_options(&["--title", "Counts", "--x", "day"], csv)[0];
    assert_eq!(line["title"]["text"], "Counts");
    assert_eq!(line["tooltip"]["trigger"], "axis");
    assert_eq!(line["series"][0]["type"], "line");
    assert_eq!(line["dataZoom"][0]["type"], "inside");
    let heat = &chart_options(&["--type", "heatmap", "--x", "day"], csv)[0];
    assert_eq!(heat["series"][0]["type"], "heatmap");
    assert_eq!(heat["series"][0]["data"].as_array().unwrap().len(), 4);
    assert_eq!(heat["yAxis"]["data"][1], "two");
    assert_eq!(heat["visualMap"]["max"], 4.0);
    let days = "day,open,high,low,close\nMon,5,9,2,7\nTue,7,10,4,6\n";
    let prices = &chart_options(&["--type", "candlestick", "--x", "day"], days)[0];
    assert_eq!(prices["series"][0]["type"], "candlestick");
    assert_eq!(
        prices["series"][0]["data"][0],
        serde_json::json!([5., 7., 2., 9.])
    );
    let dashboard = &chart_options(&["--type", "dashboard", "--x", "day"], csv)[0];
    assert_eq!(dashboard["grid"].as_array().unwrap().len(), 2);
    assert_eq!(dashboard["series"][1]["xAxisIndex"], 1);
}

#[test]
fn interactive_plot_bounds_live_windows_and_rejects_invalid_charts() {
    let series = chart_options(
        &["--live", "--window", "2", "--x", "time", "--y", "events"],
        "{\"time\":\"a\",\"events\":3}\n{\"time\":\"b\",\"events\":1}\n{\"time\":\"c\",\"events\":8}\n",
    );
    assert_eq!(
        series.last().unwrap()["series"][0]["data"],
        serde_json::json!([1., 8.])
    );
    assert_eq!(
        series.last().unwrap()["xAxis"]["data"],
        serde_json::json!(["b", "c"])
    );
    for (kind, bad) in [
        ("candlestick", "open,high,low,close\n2,1,0,3\n"),
        ("heatmap", "name\nblank\n"),
        ("echarts", r#"{"url":"file:///tmp/other"}"#),
    ] {
        Command::cargo_bin("croft")
            .unwrap()
            .args(["plot", "--print-option", "--type", kind])
            .write_stdin(bad.as_bytes().to_vec())
            .assert()
            .failure();
    }
    let text = Command::cargo_bin("croft")
        .unwrap()
        .args(["plot", "--text", "--type", "bar"])
        .write_stdin(b"1\n3\n2\n".to_vec())
        .assert()
        .success();
    assert!(!text.get_output().stdout.is_empty());
}

#[test]
fn interactive_plot_outside_croft_supplies_private_initial_file_and_live_json() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let tg = dir.path().join("tg");
    std::fs::write(
        &tg,
        r#"#!/bin/sh
set -eu
test "$1" = chart && test "$2" = --interactive && test "$3" = --live || exit 2
echo "$4"
cat "$4"
echo
cat
"#,
    )
    .unwrap();
    std::fs::set_permissions(&tg, std::fs::Permissions::from_mode(0o700)).unwrap();
    let output = Command::cargo_bin("croft")
        .unwrap()
        .args(["plot", "--live", "--window", "2", "--x", "time"])
        .env("CROFT_TG", tg)
        .env("XDG_CACHE_HOME", dir.path())
        .env_remove("CROFT_VIEW_SOCK")
        .write_stdin(b"time,value\nMon,1\nTue,2\nWed,3\n".to_vec())
        .assert()
        .success();
    let mut lines = std::str::from_utf8(&output.get_output().stdout)
        .unwrap()
        .lines();
    let file = std::path::Path::new(lines.next().unwrap());
    assert!(!file.exists(), "staged chart left behind");
    let charts: Vec<serde_json::Value> = lines
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        charts.first().unwrap()["series"][0]["data"],
        serde_json::json!([1.])
    );
    assert_eq!(
        charts.last().unwrap()["series"][0]["data"],
        serde_json::json!([2., 3.])
    );
    assert!(charts.last().unwrap().get("dataZoom").is_none());
}

#[test]
fn interactive_plot_does_not_send_options_to_a_refusing_host_or_run_tg() {
    use std::io::{BufRead, Read, Write};
    use std::os::unix::net::UnixListener;
    let tmp = tempfile::Builder::new()
        .prefix("plot")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = tmp.path().join("view");
    let server = UnixListener::bind(&socket).unwrap();
    server.set_nonblocking(true).unwrap();
    let server = std::thread::spawn(move || {
        let start = std::time::Instant::now();
        let mut conn = loop {
            match server.accept() {
                Ok((stream, _)) => break stream,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock
                        && start.elapsed().as_secs() < 5 =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(5))
                }
                Err(e) => panic!("plot client never connected: {e}"),
            }
        };
        // Accepted sockets inherit O_NONBLOCK on macOS.
        conn.set_nonblocking(false).unwrap();
        conn.set_read_timeout(Some(std::time::Duration::from_secs(3)))
            .unwrap();
        let mut line = String::new();
        std::io::BufReader::new(&conn).read_line(&mut line).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&line).unwrap()["plot"],
            true
        );
        conn.write_all(b"{\"status\":\"err\",\"message\":\"plot unavailable\"}\n")
            .unwrap();
        assert_eq!(conn.read(&mut [0; 1]).unwrap(), 0);
    });
    let output = Command::cargo_bin("croft")
        .unwrap()
        .args(["plot", "--interactive"])
        .env("CROFT_VIEW_SOCK", &socket)
        .env("CROFT_TG", "/usr/bin/true")
        .write_stdin(b"1\n2\n3\n".to_vec())
        .assert()
        .failure();
    let error = String::from_utf8_lossy(&output.get_output().stderr);
    assert!(error.contains("plot unavailable"), "{error}");
    server.join().unwrap();
}

#[test]
fn interactive_plot_dashboard_keeps_axis_names_clear_of_the_title() {
    let chart = &chart_options(
        &["--type", "dashboard", "--title", "Latency", "--x", "day"],
        "day,API,Web\nMon,11,16\nTue,22,19\n",
    )[0];
    for i in 0..2 {
        assert_eq!(chart["yAxis"][i]["nameLocation"], "middle");
        assert!(chart["grid"][i]["left"].as_u64().unwrap() >= 60);
    }
    assert!(chart["axisPointer"]["link"][0]["xAxisIndex"] == "all");
}

#[test]
fn interactive_plot_rejects_malformed_series_and_sparse_expansion() {
    let sparse = format!("1{}\n{}", ",".repeat(256), "1\n".repeat(4096));
    for (args, input, message) in [
        (&["--y", "0"][..], sparse.as_str(), "cells"),
        (
            &["--type", "echarts"][..],
            r#"{"series":["wrong",1]}"#,
            "ECharts",
        ),
        (&["--type", "echarts"][..], r#"{"series":[]}"#, "ECharts"),
        (&["--window", "2"][..], "1\n2\n", "--live"),
    ] {
        let output = Command::cargo_bin("croft")
            .unwrap()
            .args(["plot", "--print-option"])
            .args(args)
            .write_stdin(input.as_bytes().to_vec())
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "accepted invalid input for {args:?}"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(message),
            "{:?}",
            output.stderr
        );
        assert!(output.stdout.is_empty());
    }
}

#[test]
fn interactive_plot_preserves_tsv_positions_and_ignores_indented_comments() {
    let data = chart_options(
        &["--live", "--x", "time", "--y", "api"],
        "  # latency\r\ntime\tapi\tweb\r\n\t8\t6\r\nnow\t5\t\r\n",
    );
    assert_eq!(data.len(), 2);
    assert_eq!(data[1]["xAxis"]["data"], serde_json::json!(["", "now"]));
    assert_eq!(data[1]["series"][0]["data"], serde_json::json!([8., 5.]));
}

#[test]
fn interactive_plot_live_headers_may_include_numbers_and_never_rotate_out() {
    let data = chart_options(
        &["--live", "--x", "time", "--window", "1"],
        "time,2020,2021\n1,5,6\n2,7,8\n",
    );
    assert_eq!(data.len(), 2);
    assert_eq!(data[0]["series"][0]["name"], "2020");
    assert_eq!(data[1]["series"][1]["data"], serde_json::json!([8.]));
    let data = chart_options(&["--live", "--window", "1"], "name,year\nJan,1\nFeb,2\n");
    assert_eq!(data.len(), 2);
    assert_eq!(data[1]["series"][0]["name"], "year");
    let raw = chart_options(&["--live"], "Jan,10\nFeb,20\n");
    assert_eq!(raw.len(), 2);
    assert_eq!(raw[1]["series"][0]["data"], serde_json::json!([10., 20.]));
    assert_eq!(
        chart_options(&["--live"], "only,42\n")[0]["series"][0]["data"],
        serde_json::json!([42.])
    );
}

#[test]
fn interactive_plot_live_missing_samples_keep_their_column_without_accepting_text() {
    let args = ["--live", "--x", "time", "--y", "value", "--window", "1"];
    for input in [
        "time,value\na,\nb,8\nc,\nd,12",
        "{\"time\":\"a\",\"value\":null}\n{\"time\":\"b\",\"value\":8}\n{\"time\":\"c\"}\n{\"time\":\"d\",\"value\":12}\n",
    ] {
        let data = chart_options(&args, input);
        assert_eq!(data.len(), 4);
        for (frame, expected) in data.iter().zip([None, Some(8.), None, Some(12.)]) {
            assert_eq!(frame["series"][0]["name"], "value");
            assert_eq!(frame["series"][0]["data"], serde_json::json!([expected]));
        }
    }
    let data = chart_options(&["--live", "--window", "1"], "time,value\na,8\nb,\nc,3\n");
    assert_eq!(data[1]["series"][0]["data"], serde_json::json!([null]));
    assert_eq!(data[2]["series"][0]["data"], serde_json::json!([3.]));
    for input in [
        "time,value\na,8\nb,broken\n",
        "time,other\na,5\n",
        "{\"time\":\"a\",\"value\":8}\n{invalid}\n",
    ] {
        Command::cargo_bin("croft")
            .unwrap()
            .args(["plot", "--print-option"])
            .args(args)
            .write_stdin(input.as_bytes().to_vec())
            .assert()
            .failure();
    }
}

#[test]
fn interactive_plot_sparse_first_row_preserves_the_header_delimiter_and_series() {
    let data = chart_options(
        &["--live", "--window", "1", "--x", "time", "--y", "value"],
        "time,value\nJan\nFeb,10\n",
    );
    assert_eq!(data[0]["series"][0]["data"], serde_json::json!([null]));
    assert_eq!(data[1]["series"][0]["data"], serde_json::json!([10.]));
    for samples in [
        "time,api,web\na,,\nb,4,\nc,,9\n",
        "{\"time\":\"a\",\"api\":null,\"web\":null}\n{\"time\":\"b\",\"api\":4}\n{\"time\":\"c\",\"web\":9}\n",
    ] {
        let frames = chart_options(&["--live", "--window", "1", "--x", "time"], samples);
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[1]["series"][0]["data"], serde_json::json!([4.]));
        assert_eq!(frames[2]["series"][0]["data"], serde_json::json!([null]));
        assert_eq!(frames[2]["series"][1]["data"], serde_json::json!([9.]));
    }
    // An auto-detected column containing real text is still not a numeric series.
    let mixed = chart_options(
        &["--live", "--x", "time"],
        "time,name,value\n1,blue,9\n2,red,10\n",
    );
    assert_eq!(mixed[0]["series"].as_array().unwrap().len(), 1);
    assert_eq!(mixed[0]["series"][0]["name"], "value");
}

fn check_renderer(dir: &std::path::Path, behaviour: &str) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("tg");
    let script = r#"#!/usr/bin/env python3
import sys, pathlib, json, urllib.parse, re
folder=pathlib.Path(__file__).parent
mode="MODE"
def say(event,**fields):
    print(json.dumps(dict(event=event,view='preview',**fields)),flush=True)
for raw in sys.stdin:
    with (folder/'trace').open('a') as out: out.write(raw)
    obj=json.loads(raw)
    if obj.get('op')=='open':
        origin=obj['spec']['url']
        if mode=='redirect': origin="https://outside.invalid/"
        say('page',url=origin)
        say('page',loading=False)
    if obj.get('op')=='navigate':
        script=urllib.parse.unquote(obj['url'])
        marker=re.search(r"croft-check-[a-f0-9]+:", script)[0]
        say('console',level='warn',text='example warning')
        say('console',level='info',text='croft-check-wrong:'+json.dumps({'ok':True}))
        if mode=='silent': continue
        if mode.startswith('parts-'):
            size=40000 if mode=='parts-big' else 1500
            report=json.dumps(dict(ok=True,text='x🌙'*size,completed=3),ensure_ascii=False)
            parts=[report[i:i+480] for i in range(0,len(report),480)]
            for i,part in enumerate(parts):
                if i==1 and mode=='parts-missing': continue
                tag='=' if i==len(parts)-1 else '+'
                say('console',level='info',text=marker+tag+str(i)+':'+part)
            continue
        failed=mode in ('fail','failed-and-bad')
        say('console',level='info',text=marker+json.dumps(dict(ok=not failed,title='Test app',text='Done',completed=3,error='assertion failed' if failed else None)))
    if obj.get('op')=='snapshot':
        picture="iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="
        if mode=='late': continue
        if mode=='lost': sys.exit(1)
        if mode=='after-redirect': say('page',url='http://localhost:1234/')
        say('snapshot',request=obj['request'],png='bad' if mode in ('bad-png','failed-and-bad') else picture)
"#;
    std::fs::write(&path, script.replace("MODE", behaviour)).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
    path
}

fn doctor_renderer(dir: &std::path::Path, mode: &str) -> std::path::PathBuf {
    use base64::Engine as _;
    use std::os::unix::fs::PermissionsExt;

    let encode = |left: [u8; 3], right: [u8; 3]| {
        let image =
            image::RgbImage::from_fn(40, 20, |x, _| image::Rgb(if x < 20 { left } else { right }));
        let mut data = std::io::Cursor::new(Vec::new());
        image.write_to(&mut data, image::ImageFormat::Png).unwrap();
        base64::engine::general_purpose::STANDARD.encode(data.into_inner())
    };
    let tg = dir.join("tg");
    let script = r#"#!/usr/bin/env python3
import json, pathlib, sys
root = pathlib.Path(__file__).parent
assert sys.argv[1]=='serve'
mode = 'MODE'
def emit(event, **fields):
    print(json.dumps(dict(event=event,view='preview',**fields)),flush=True)
emit('hello',version='0.2.0',protocol='1.3')
for line in sys.stdin:
    req = json.loads(line)
    with (root/'trace').open('a') as out:
        out.write(line)
    if req['op']!='open' or mode=='silent': continue
    spec = req['spec']
    chart = 'chart' in spec
    assert chart or 'html' in spec
    if mode=='bad':
        emit('frame',frame=1,png='not a png')
        continue
    emit('frame',frame=2 if chart else 1,png='CHART_PNG' if chart and mode!='stale' else 'HTML_PNG')
"#;
    let script = script
        .replace("MODE", mode)
        .replace("HTML_PNG", &encode([220, 48, 48], [32, 196, 80]))
        .replace("CHART_PNG", &encode([32, 196, 80], [40, 86, 224]));
    std::fs::write(&tg, script).unwrap();
    std::fs::set_permissions(&tg, std::fs::Permissions::from_mode(0o700)).unwrap();
    tg
}

#[test]
fn preview_doctor_renders_both_samples_offline_and_treats_bundles_as_optional() {
    let dir = tempfile::tempdir().unwrap();
    let tg = doctor_renderer(dir.path(), "ok");
    let libs = dir.path().join("libs");
    std::fs::create_dir_all(libs.join("mermaid/dist")).unwrap();
    std::fs::write(libs.join("mermaid/dist/mermaid.min.js"), "/* test */").unwrap();
    let out = Command::cargo_bin("croft")
        .unwrap()
        .args(["preview", "doctor", "--json"])
        .env("CROFT_TG", tg)
        .env("CROFT_PREVIEW_LIBS", libs)
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["html"], "passed");
    assert_eq!(report["tgk"], "0.2.0");
    assert_eq!(report["chart"], "passed");
    assert_eq!(report["bundles"]["Mermaid"], true);
    assert_eq!(report["bundles"]["Vega-Lite"], false);
    let trace = std::fs::read_to_string(dir.path().join("trace")).unwrap();
    assert!(trace.contains("<script>") && trace.contains("\"chart\""));
    assert!(!trace.contains("\"url\"") && !trace.contains("/* test */"));
}

#[test]
fn preview_doctor_rejects_missing_broken_silent_and_stale_renderers() {
    let mut outcomes = Vec::new();
    for mode in ["missing", "bad", "silent", "stale"] {
        let dir = tempfile::tempdir().unwrap();
        let tg = if mode == "missing" {
            dir.path().join("absent")
        } else {
            doctor_renderer(dir.path(), mode)
        };
        let out = Command::cargo_bin("croft")
            .unwrap()
            .args(["preview", "doctor", "--json", "--timeout", "1"])
            .env("CROFT_TG", tg)
            .assert()
            .failure();
        let report: serde_json::Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
        assert_eq!(report["ok"], false, "{mode}");
        outcomes.push((report["html"].clone(), report["chart"].clone()));
        assert!(
            !report
                .to_string()
                .contains(dir.path().to_string_lossy().as_ref())
        );
    }
    assert_eq!(
        serde_json::json!(outcomes),
        serde_json::json!([
            ["unavailable", "skipped"],
            ["failed", "skipped"],
            ["timed_out", "timed_out"],
            ["passed", "wrong_frame"]
        ])
    );
}

#[test]
fn preview_check_reports_interactions_and_creates_a_private_png() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let picture = tmp.path().join("sample.png");
    let tg = check_renderer(tmp.path(), "ok");
    let steps = r##"[{"action":"fill","selector":"#task","value":"milk"},{"action":"click","selector":"#add"},{"action":"expect","selector":"li","text":"milk"}]"##;
    let out = Command::cargo_bin("croft")
        .unwrap()
        .args([
            "preview",
            "check",
            "http://127.0.0.1:5123/tasks",
            "--steps",
            "-",
            "--screenshot",
        ])
        .arg(&picture)
        .env("CROFT_TG", &tg)
        .write_stdin(steps.as_bytes().to_vec())
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(report["title"], "Test app");
    assert_eq!(report["completed"], 3);
    assert!(report.to_string().contains("example warning"));
    assert!(std::fs::read(&picture).unwrap().starts_with(b"\x89PNG"));
    assert_eq!(
        std::fs::metadata(&picture).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let trace = std::fs::read_to_string(tmp.path().join("trace")).unwrap();
    assert!(trace.contains("javascript:") && trace.contains("milk"));
}

#[test]
fn preview_check_refuses_remote_targets_scripts_and_overwrites_before_launch() {
    let tmp = tempfile::tempdir().unwrap();
    let picture = tmp.path().join("sample.png");
    let tg = check_renderer(tmp.path(), "ok");
    std::fs::write(&picture, "unchanged").unwrap();
    for (url, plan, existing) in [
        (
            "http://localhost:8123/",
            r#"[{"action":"evaluate","script":"alert(1)"}]"#,
            false,
        ),
        (
            "http://localhost:8123/",
            r#"[{"action":"click","selector":"a","other":true}]"#,
            false,
        ),
        (
            "http://localhost:8123/",
            r#"[{"action":"fill","selector":"input"}]"#,
            false,
        ),
        ("https://outside.invalid/", "[]", false),
        ("file:///tmp/a", "[]", false),
        ("http://user:pw@127.0.0.1:3000/", "[]", false),
        ("http://localhost:8123/", "[]", true),
    ] {
        let mut cmd = Command::cargo_bin("croft").unwrap();
        cmd.args(["preview", "check", url, "--steps", "-"])
            .env("CROFT_TG", &tg)
            .write_stdin(plan.as_bytes().to_vec());
        if existing {
            cmd.arg("--screenshot").arg(&picture);
        }
        let out = cmd.assert().failure();
        let error = String::from_utf8_lossy(&out.get_output().stderr);
        let expected = if existing {
            "already exists"
        } else if plan == "[]" {
            "loopback"
        } else {
            "Invalid preview steps"
        };
        assert!(error.contains(expected), "{error}");
        assert!(!error.contains("user:pw"));
    }
    assert!(!tmp.path().join("trace").exists());
    assert_eq!(std::fs::read_to_string(&picture).unwrap(), "unchanged");
}

#[test]
fn preview_check_reports_failed_assertions_and_stops_on_redirect_timeout_or_bad_png() {
    for mode in ["fail", "redirect", "silent", "bad-png"] {
        let tmp = tempfile::tempdir().unwrap();
        let tg = check_renderer(tmp.path(), mode);
        let picture = tmp.path().join("sample.png");
        let out = Command::cargo_bin("croft")
            .unwrap()
            .args([
                "preview",
                "check",
                "http://[::1]:4831/",
                "--timeout",
                "2",
                "--screenshot",
            ])
            .arg(&picture)
            .env("CROFT_TG", &tg)
            .assert()
            .failure();
        let trace = std::fs::read_to_string(tmp.path().join("trace")).unwrap();
        if mode == "fail" {
            assert!(picture.is_file());
            let report: serde_json::Value =
                serde_json::from_slice(&out.get_output().stdout).unwrap();
            assert_eq!(report["ok"], false);
            assert_eq!(report["error"], "assertion failed");
        } else {
            assert!(!picture.exists());
        }
        if mode == "redirect" {
            assert!(
                !trace.contains("javascript:"),
                "origin change must stop actions"
            );
        }
        if mode == "silent" {
            assert!(String::from_utf8_lossy(&out.get_output().stderr).contains("Timed out"));
        }
    }
}

#[test]
fn preview_check_preserves_the_result_when_snapshot_capture_fails() {
    for mode in [
        "bad-png",
        "lost",
        "late",
        "after-redirect",
        "cannot-write",
        "failed-and-bad",
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let tg = check_renderer(tmp.path(), mode);
        let dest = tmp.path().join(if mode == "cannot-write" {
            "missing/file.png"
        } else {
            "result.png"
        });
        let out = Command::cargo_bin("croft")
            .unwrap()
            .args([
                "preview",
                "check",
                "http://127.0.0.1:4831/",
                "--timeout",
                "2",
                "--screenshot",
            ])
            .arg(&dest)
            .env("CROFT_TG", &tg)
            .assert()
            .failure();
        let output = out.get_output();
        let report: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
                panic!(
                    "{mode} lost the finished report: {}",
                    String::from_utf8_lossy(&output.stderr)
                )
            });
        assert_eq!(report["ok"], false);
        assert_eq!(report["completed"], 3);
        assert_eq!(report["text"], "Done");
        assert_eq!(report["console"].as_array().unwrap().len(), 1);
        if mode == "failed-and-bad" {
            assert_eq!(report["error"], "assertion failed");
        }
        assert!(
            report["screenshot_error"]
                .as_str()
                .is_some_and(|why| !why.is_empty())
        );
        assert!(report["screenshot"].is_null());
        assert!(!dest.exists());
    }
}

#[test]
fn preview_check_preserves_long_unicode_reports_across_console_events() {
    let tmp = tempfile::tempdir().unwrap();
    let tg = check_renderer(tmp.path(), "parts-ok");
    let out = Command::cargo_bin("croft")
        .unwrap()
        .args(["preview", "check", "http://127.0.0.1:4831/"])
        .env("CROFT_TG", &tg)
        .assert()
        .success();
    let report: serde_json::Value = serde_json::from_slice(&out.get_output().stdout).unwrap();
    assert_eq!(report["text"], "x🌙".repeat(1500));
    assert_eq!(report["console"].as_array().unwrap().len(), 1);
}

#[test]
fn preview_check_rejects_missing_or_unbounded_console_parts() {
    for (mode, reason) in [("parts-missing", "sequence"), ("parts-big", "too large")] {
        let tmp = tempfile::tempdir().unwrap();
        let tg = check_renderer(tmp.path(), mode);
        let out = Command::cargo_bin("croft")
            .unwrap()
            .args(["preview", "check", "http://127.0.0.1:4831/"])
            .env("CROFT_TG", &tg)
            .assert()
            .failure();
        assert!(out.get_output().stdout.is_empty());
        let stderr = String::from_utf8_lossy(&out.get_output().stderr);
        assert!(stderr.contains(reason), "{mode} {stderr}");
    }
}
