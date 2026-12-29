//! Sending the user's extensions along with their config (#3095): the ones
//! croft added here from its signed index are added on the remote too, each as
//! a bundle (`croft extension bundle`) with the program for that machine. The
//! remote's own `croft extension install` checks it against the signed index,
//! as for a file the user carried there, and what it may run is asked there.

use super::*;
use crate::config_sync::SyncState;
use std::time::Duration;

/// Fetches the bundle of an extension for a target triple: of the version whose
/// manifest has the given sha256, or without one, of the index's.
type Bundle<'a> = &'a dyn Fn(&str, &str, Option<&str>) -> Result<Vec<u8>>;

/// Send the extensions in the background, so a session never waits for a
/// download. It is told of in `config-sync.log`; the terminal belongs to the
/// remote croft by now.
pub(super) fn spawn_extension_push(ssh: &SshControl) {
    // What a developer has installed is no part of a test.
    if cfg!(test) {
        return;
    }
    let (host, socket) = (ssh.host.clone(), ssh.socket_path.clone());
    let _ = thread::Builder::new()
        .name(String::from("ext-push"))
        .spawn(move || push_extensions_now(&host, &socket, false, &mut config_sync_log()));
}

/// Send the extensions `host` was not sent yet, unless the user keeps their
/// config from it. `asked` when the user asked for it just now.
pub(super) fn push_extensions_now(
    host: &str,
    socket: &Path,
    asked: bool,
    log: &mut dyn FnMut(String),
) {
    let excluded = SyncExclusions::load().current();
    if excluded.is_none_or(|(hosts, _)| crate::config_sync::host_excluded(host, &hosts)) {
        return;
    }
    push_extensions(
        host,
        socket,
        &|| sendable(&crate::ext_manifest::user_extensions_dir()),
        &SyncState::path().with_file_name("extension-sync.json"),
        &|id, triple, only| crate::mcp::bundle::download(id, Some(triple), only),
        asked,
        log,
    );
}

/// The extensions in `dir` that can go to another machine, each with its
/// manifest's sha256: enabled, and added by croft from the signed index, so not
/// a manifest of the user's own.
fn sendable(dir: &Path) -> Vec<(String, String)> {
    crate::ext_manifest::read_extension_sources(dir)
        .iter()
        .filter_map(|source| {
            let id = crate::ext_manifest::parse(source).ok()?.id;
            Some((id, crate::net::sha256_hex(source.as_bytes())))
        })
        .filter(|(id, _)| {
            crate::mcp::registry_index::is_index_entry(id)
                && crate::mcp::catalog::is_removable(dir, id)
                && !crate::mcp::catalog::is_disabled(dir, id)
        })
        .collect()
}

/// Send each of `extensions` that `host` was not sent before. What was sent is
/// kept at `state_path`: an extension the user removes on the remote stays
/// removed, until this machine has another version of it.
///
/// So what is about to be installed is noted before it is, and nothing is
/// installed that cannot be noted. A note left by a send nobody saw the end of
/// may stand for an extension that arrived and was removed since; only a user
/// who `asked` has it sent again.
///
/// One send to a host at a time, from this croft or another: were two to
/// overlap, the last to install could be the first to note what it sent, and
/// the newer version would never go there again.
fn push_extensions(
    host: &str,
    socket: &Path,
    extensions: &dyn Fn() -> Vec<(String, String)>,
    state_path: &Path,
    bundle: Bundle,
    asked: bool,
    log: &mut dyn FnMut(String),
) {
    let _one_at_a_time = match lock_host(state_path, host, LOCK_LIMIT) {
        Ok(lock) => lock,
        Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {
            return log(format!(
                "Extensions: another croft is still sending to {host}; the next connect, or `croft sync-config {host}`, sends what is left"
            ));
        }
        Err(e) => return log(format!("Extensions: nothing sent to {host}: {e}")),
    };
    let extensions = extensions();
    let state = SyncState::load(state_path);
    let new: Vec<_> = extensions
        .iter()
        .filter(|(id, sha256)| {
            let sent = state.file(host, id).and_then(|s| s.pushed.as_ref());
            sent != Some(sha256)
        })
        .collect();
    if new.is_empty() {
        return;
    }
    let ids: Vec<&str> = new.iter().map(|(id, _)| id.as_str()).collect();
    let Some(there) = look_at_remote(host, socket, &ids) else {
        // No croft there yet, or one from before `croft extension`: the next
        // connect tries again.
        log(format!(
            "Extensions: the croft on {host} cannot add {} yet",
            ids.join(", ")
        ));
        return;
    };
    let mut lane = None;
    for (id, sha256) in new {
        let has = there.extensions.get(id);
        if has.is_some_and(Option::is_none) {
            log(format!(
                "Extensions: left '{id}' alone: {host} has one of your own"
            ));
            continue;
        }
        let unseen = state.file(host, id).and_then(|s| s.sending.as_ref()) == Some(sha256);
        if unseen && has.is_none() && !asked {
            log(format!(
                "Extensions: left '{id}' out: it is not on {host}, but sending it there was cut short before, so you may have removed it since; `croft sync-config {host}` sends it"
            ));
            continue;
        }
        let same = has.is_some_and(|there| there.as_ref() == Some(sha256));
        // Another version there gives way to this machine's only, not to a newer
        // one that nobody asked for.
        let only = has.map(|_| sha256.as_str());
        let sent = if same {
            Ok(())
        } else {
            bundle(id, &there.triple, only).and_then(|bytes| {
                let lane = lane.get_or_insert_with(|| bulk::establish(host, socket, |_| {}));
                let number = next_number(state_path, host, since_epoch())
                    .context("not sent, as that could not be noted here")?;
                let name = ship_there(&lane.lane, host, socket, &bytes, number)?;
                note(state_path, host, id, |file| {
                    file.sending = Some(sha256.clone());
                })
                .context("not installed, as that could not be noted here")?;
                let installed = install_there(&lane.lane, host, socket, &name);
                if matches!(installed, Err(NotInstalled::Refused(_))) {
                    // Should this fail, it is taken for one cut short.
                    let _ = note(state_path, host, id, |file| file.sending = None);
                }
                installed.map_err(NotInstalled::into_error)
            })
        };
        match sent {
            Ok(()) => {
                let noted = note(state_path, host, id, |file| {
                    file.pushed = Some(sha256.clone());
                    file.sending = None;
                });
                match noted {
                    Ok(()) if same => {}
                    Ok(()) => log(format!("Extensions: added '{id}' on {host}")),
                    Err(e) => log(format!(
                        "Extensions: '{id}' is on {host}, but that could not be noted here ({e})"
                    )),
                }
            }
            Err(e) => log(format!("Extensions: could not add '{id}' on {host}: {e:#}")),
        }
    }
}

/// Keep `change` to what is known of `id` on `host`. Tried a few times.
fn note(
    state_path: &Path,
    host: &str,
    id: &str,
    change: impl Fn(&mut crate::config_sync::FileState),
) -> std::io::Result<()> {
    let note = || SyncState::update(state_path, |state| change(state.file_mut(host, id)));
    note()
        .or_else(|_| {
            thread::sleep(Duration::from_millis(200));
            note()
        })
        .or_else(|_| {
            thread::sleep(Duration::from_secs(1));
            note()
        })
}

/// How long a send waits for another one to the same host.
const LOCK_LIMIT: Duration = Duration::from_secs(120);
/// How long the remote may take to say what it has.
const LOOK_LIMIT: Duration = Duration::from_secs(60);
/// How long the remote may take to install a bundle, which it checks against
/// the signed index over its own network. It stops itself at
/// [`REMOTE_INSTALL_SECS`], after waiting for another one for as long as
/// [`REMOTE_WAIT_SECS`], before ssh is given up on here.
const INSTALL_LIMIT: Duration = Duration::from_secs(REMOTE_WAIT_SECS + REMOTE_INSTALL_SECS + 30);
const REMOTE_WAIT_SECS: u64 = 250;
const REMOTE_INSTALL_SECS: u64 = 240;

/// How long `bytes` may take on `lane`: four times what its limit allows for,
/// and a minute to get going.
fn transfer_limit(lane: &bulk::BulkLane, bytes: usize) -> Duration {
    let secs = bytes as u64 / 1024 / u64::from(lane.bwlimit_kbps().max(1));
    Duration::from_secs(60 + 4 * secs)
}

/// Wait for any other send to `host` to end, but no longer than `limit`. Let
/// go of when dropped.
fn lock_host(state_path: &Path, host: &str, limit: Duration) -> std::io::Result<std::fs::File> {
    if let Some(dir) = state_path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::config_sync::lock_file_within(&host_file(state_path, host), limit)
}

/// The lock of `host`, whose name can hold what a file's cannot.
fn host_file(state_path: &Path, host: &str) -> PathBuf {
    let host = host.to_ascii_lowercase();
    let name = &crate::net::sha256_hex(host.as_bytes())[..16];
    state_path.with_file_name(format!("extension-sync-{name}"))
}

/// The number of the next bundle for `host`, higher than any before it: `now`,
/// or the one after the last when the clock was set back. Kept before it is
/// used. Its host's lock is held.
fn next_number(state_path: &Path, host: &str, now: u128) -> std::io::Result<u128> {
    let path = host_file(state_path, host).with_extension("last");
    let last: Option<u128> = match std::fs::read_to_string(&path) {
        Ok(text) => Some(text.trim().parse().map_err(std::io::Error::other)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let next = last.map_or(now, |last| now.max(last + 1));
    crate::private_file::write_private_atomically(&path, next.to_string().as_bytes())
        .map_err(std::io::Error::other)?;
    Ok(next)
}

/// Microseconds, to number bundles by.
fn since_epoch() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros()
}

/// What a remote says before anything is sent to it.
#[derive(Debug, PartialEq, Eq)]
struct Remote {
    /// The target its programs are for, or what it calls itself when croft
    /// builds none for it. An extension without a program goes there all the same.
    triple: String,
    /// Which of the extensions it has: the sha256 of the manifest croft put
    /// there, or `None` for the user's own.
    extensions: std::collections::BTreeMap<String, Option<String>>,
}

/// Look at the remote's machine and extensions. `None` when its croft cannot
/// install a bundle, or it cannot be asked.
fn look_at_remote(host: &str, socket: &Path, ids: &[&str]) -> Option<Remote> {
    let mut script = format!(
        "{REMOTE_CROFT}croft extension install --help 2>/dev/null | grep -q keep-disabled || exit 1\nmkdir -p \"$HOME/.cache/croft\"\nuname -sm\nuname -o 2>/dev/null || echo\n"
    );
    for id in ids {
        let id = shell_quote(id);
        script.push_str(&format!(
            r#"d="${{XDG_CONFIG_HOME:-$HOME/.config}}/croft/extensions/"{id}
if [ -f "$d/extension.toml" ]; then
  h=$( (sha256sum < "$d/extension.toml" || shasum -a 256 < "$d/extension.toml") 2>/dev/null | cut -d' ' -f1)
  if [ -n "$h" ] && grep -q "$h" "$d/.croft-added" 2>/dev/null; then echo "$h" {id}; else echo own {id}; fi
fi
"#
        ));
    }
    script.push_str("exit 0\n");
    let mut command = ssh_socket_read(socket, host, &script);
    let keep = crate::proc::Keep::All { cap: 1024 * 1024 };
    let out = bounded(keep, LOOK_LIMIT).run(&mut command).ok()?;
    if !out.status.success() {
        return None;
    }
    parse_remote(&out.stdout.text())
}

/// Puts croft on the `PATH` of a remote command, as the session's launch does.
const REMOTE_CROFT: &str = "export PATH=\"$HOME/.cargo/bin:$PATH\"\n";

fn parse_remote(said: &str) -> Option<Remote> {
    let mut lines = said.lines();
    let machine = lines.next()?;
    let (system, arch) = machine.split_once(' ')?;
    let system = match (system, lines.next()?) {
        (_, "Android") => "android",
        ("Linux", _) => "linux",
        ("Darwin", _) => "macos",
        _ => "",
    };
    let arch = match arch {
        "amd64" => "x86_64",
        "arm64" => "aarch64",
        arch => arch,
    };
    let triple = crate::ext_payload::triple_for(system, arch);
    Some(Remote {
        triple: triple.unwrap_or(machine).to_string(),
        extensions: lines
            .filter_map(|line| line.split_once(' '))
            .map(|(has, id)| {
                let sha256 = (has != "own").then(|| has.to_string());
                (id.to_string(), sha256)
            })
            .collect(),
    })
}

/// Ship `bundle` over `lane`, and say what it is called in the remote's home.
fn ship_there(
    lane: &bulk::BulkLane,
    host: &str,
    socket: &Path,
    bundle: &[u8],
    number: u128,
) -> Result<String> {
    let local = scratch_file("extension", bundle)?;
    let name = bundle_name(&sender(), number);
    let mut ship = ship_file_rsync_command(lane, socket, &local, &format!("{host}:{name}"));
    let limit = transfer_limit(lane, bundle.len());
    let shipped = run_quietly(&mut ship, limit).or_else(|rsync| {
        // Either side may have no rsync, as for the config files (#960).
        stream_there(lane, host, socket, &name, bundle)
            .with_context(|| format!("sending it (rsync: {rsync:#})"))
    });
    let _ = std::fs::remove_file(&local);
    shipped.map(|()| name)
}

/// Why an extension is not known to be installed.
enum NotInstalled {
    /// The croft there said no.
    Refused(anyhow::Error),
    /// Nobody saw how it ended: the connection was lost, or it took too long.
    Unseen(anyhow::Error),
}

impl NotInstalled {
    fn into_error(self) -> anyhow::Error {
        match self {
            Self::Refused(e) | Self::Unseen(e) => e,
        }
    }
}

/// What the names of the bundles this machine ships start with.
fn sender() -> String {
    let own = (
        crate::session_host::client_name(),
        crate::paths::croft_cache_dir(),
    );
    let own = crate::net::sha256_hex(format!("{own:?}").as_bytes());
    format!("from-{}-", &own[..16])
}

/// What `sender` calls the bundle of this number in the remote's home.
fn bundle_name(sender: &str, number: u128) -> String {
    format!(".cache/croft/{sender}{number}.croft-extension")
}

/// What the remote runs to install the bundle shipped there as `name`.
///
/// Its ssh may have been given up on: before it started, or while it ran. So
/// that it can't undo a later one, each install first removes what `sender`
/// shipped before it, without which an earlier one that starts only now ends
/// at once, and then waits for one that is running. The lock names whoever
/// runs, the installer itself too: it may go on when its shell is gone.
fn install_script(sender: &str, name: &str) -> String {
    format!(
        r#"{REMOTE_CROFT}cd "$HOME" || exit 1
mine={name} lock=.cache/croft/extension-install.lock
at() {{ a=${{1#.cache/croft/{sender}}}; echo "${{a%.croft-extension}}"; }}
for f in .cache/croft/{sender}*.croft-extension; do
  [ "$(at "$f")" -lt "$(at "$mine")" ] 2>/dev/null && rm -f "$f"
done
n=0
until mkdir "$lock" 2>/dev/null; do
  n=$((n + 1))
  if [ $n -gt {REMOTE_WAIT_SECS} ]; then
    rm -f "$mine"; echo 'another install is still running there' >&2; exit 1
  fi
  runs=
  for p in $(cat "$lock/pid" 2>/dev/null); do kill -0 "$p" 2>/dev/null && runs=1; done
  if [ $n -gt 3 ] && [ -z "$runs" ]; then rm -rf "$lock"; fi
  sleep 1
done
echo $$ > "$lock/pid"
if [ -f "$mine" ]; then
  sh -c 'echo $$ >> "$1"; exec croft extension install --keep-disabled "$2"' sh "$lock/pid" "$HOME/$mine" & c=$!
  (sleep {REMOTE_INSTALL_SECS}; kill -9 $c) </dev/null >/dev/null 2>&1 & w=$!
  wait $c; got=$?; kill $w 2>/dev/null
else
  got=1; echo 'a later send took its place' >&2
fi
rm -rf "$mine" "$lock"; exit $got"#
    )
}

/// Have the croft on `host` install the bundle shipped there as `name`.
fn install_there(
    lane: &bulk::BulkLane,
    host: &str,
    socket: &Path,
    name: &str,
) -> std::result::Result<(), NotInstalled> {
    let mut install = lane.ssh_command(socket);
    install.arg(host).arg(install_script(&sender(), name));
    let ran = bounded(crate::proc::Keep::Nothing, INSTALL_LIMIT)
        .run(&mut install)
        .map_err(|e| NotInstalled::Unseen(not_run(e, INSTALL_LIMIT)))?;
    succeeded(ran.status, &ran.stderr.text()).map_err(|e| match ran.status.code() {
        // ssh's own code for a connection that failed, and what a shell makes
        // of an install that was killed.
        None | Some(128..) => NotInstalled::Unseen(e),
        Some(_) => NotInstalled::Refused(e),
    })
}

/// Pipe `bundle` through ssh into `name` in the remote's home, no faster than
/// rsync is let on this lane.
fn stream_there(
    lane: &bulk::BulkLane,
    host: &str,
    socket: &Path,
    name: &str,
    bundle: &[u8],
) -> Result<()> {
    use std::io::Write as _;
    const CHUNK_KB: usize = 64;
    let mut command = lane.writing_ssh_command(socket);
    command
        .arg(host)
        .arg(format!(
            "cat > \"$HOME/{name}\" || {{ rm -f \"$HOME/{name}\"; exit 1; }}"
        ))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let child = crate::proc::spawn_retrying_busy(&mut command)?;
    let pause = Duration::from_secs_f64(CHUNK_KB as f64 / f64::from(lane.bwlimit_kbps().max(1)));
    let limit = transfer_limit(lane, bundle.len());
    let mut whole = false;
    let out = bulk::feed_within(child, limit, |mut stdin| {
        for (i, chunk) in bundle.chunks(CHUNK_KB * 1024).enumerate() {
            if i > 0 {
                thread::sleep(pause);
            }
            stdin.write_all(chunk)?;
        }
        whole = true;
        Ok(())
    })
    .map_err(|e| match e.kind() {
        std::io::ErrorKind::TimedOut => took_too_long(limit),
        _ => e.into(),
    })?;
    // What the remote said tells more than that it stopped reading.
    succeeded(out.status, &String::from_utf8_lossy(&out.stderr))?;
    anyhow::ensure!(whole, "the connection closed before all of it was sent");
    Ok(())
}

/// How the commands of a send run: off the terminal, and killed with what they
/// started at `limit`. The send holds its host's lock meanwhile, so one that
/// never ended would keep every later send away.
fn bounded(stdout: crate::proc::Keep, limit: Duration) -> crate::proc::Bounded {
    crate::proc::Bounded {
        stdout,
        stderr: crate::proc::Keep::Tail(4096),
        apart: crate::proc::Apart::Session,
        limit,
        retry_busy: true,
    }
}

/// Run `command`, with the last thing it said as the error.
fn run_quietly(command: &mut Command, limit: Duration) -> Result<()> {
    match bounded(crate::proc::Keep::Nothing, limit).run(command) {
        Ok(ran) => succeeded(ran.status, &ran.stderr.text()),
        Err(e) => Err(not_run(e, limit)),
    }
}

fn not_run(e: crate::proc::RunError, limit: Duration) -> anyhow::Error {
    match e {
        crate::proc::RunError::TimedOut => took_too_long(limit),
        e => anyhow::anyhow!("it could not be run: {e:?}"),
    }
}

fn took_too_long(limit: Duration) -> anyhow::Error {
    anyhow::anyhow!("stopped after {} seconds without an end", limit.as_secs())
}

/// The last thing a command that failed said, as the error.
fn succeeded(status: std::process::ExitStatus, stderr: &str) -> Result<()> {
    if status.success() {
        return Ok(());
    }
    match stderr.lines().map(str::trim).rfind(|line| !line.is_empty()) {
        Some(line) => anyhow::bail!("{line}"),
        None => anyhow::bail!("it exited with {status}"),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A command that never ends is stopped at the limit, one that is fed too,
    /// so a stuck send lets go of its host.
    #[test]
    fn a_stuck_send_is_stopped() {
        let short = Duration::from_millis(300);
        let mut stuck = crate::proc::command("sh");
        stuck.args(["-c", "sleep 60"]);
        let e = run_quietly(&mut stuck, short).unwrap_err();
        assert!(e.to_string().contains("stopped after"), "{e}");

        let mut stuck = crate::proc::command("sleep");
        let child = stuck.arg("60").stdin(Stdio::piped()).spawn().unwrap();
        let e = bulk::feed_within(child, short, |mut stdin| {
            use std::io::Write as _;
            // More than a pipe holds, so the write itself is stuck.
            stdin.write_all(&vec![0; 4 << 20])
        })
        .unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);

        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("state.json");
        let _other = lock_host(&state, "box", short).unwrap();
        let e = lock_host(&state, "BOX", short).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
    }

    /// An install whose ssh was given up on cannot undo a later one: not when
    /// it still runs, nor when it starts only after.
    #[test]
    fn a_later_install_has_the_last_word() {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join(".cargo/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(home.path().join(".cache/croft")).unwrap();
        crate::proc::stand_in_script(
            &bin,
            "croft",
            "read -r what < \"$4\"\n[ \"$what\" = slow ] && sleep 2\necho \"$what\" >> \"$HOME/installed\"\n",
        );
        let ship = |at: u128, what: &str| {
            let name = bundle_name("from-me-", at);
            std::fs::write(home.path().join(&name), format!("{what}\n")).unwrap();
            let mut run = crate::proc::command("sh");
            run.arg("-c").arg(install_script("from-me-", &name));
            run.env("HOME", home.path()).stderr(Stdio::null());
            run
        };
        let installed = || std::fs::read_to_string(home.path().join("installed")).unwrap();

        let mut running = ship(1, "slow").spawn().unwrap();
        let started = home.path().join(".cache/croft/extension-install.lock/pid");
        while !started.exists() {
            thread::sleep(Duration::from_millis(10));
        }
        // It has to have opened its bundle, too, which the next one removes.
        thread::sleep(Duration::from_millis(500));
        assert!(ship(2, "next").status().unwrap().success());
        assert!(running.wait().unwrap().success());
        assert_eq!(installed(), "slow\nnext\n");

        let mut late = ship(3, "late");
        assert!(ship(4, "last").status().unwrap().success());
        assert!(!late.status().unwrap().success());
        assert_eq!(installed(), "slow\nnext\nlast\n");

        // Nor does a clock that was set back in between change which is later.
        let state = home.path().join("sync/state.json");
        std::fs::create_dir_all(state.parent().unwrap()).unwrap();
        let older = next_number(&state, "box", 2_000_000).unwrap();
        let newer = next_number(&state, "BOX", 1_000_000).unwrap();
        let mut late = ship(older, "from the future");
        assert!(ship(newer, "from the past").status().unwrap().success());
        assert!(!late.status().unwrap().success());
        assert!(installed().ends_with("last\nfrom the past\n"));

        // One that starts late, when the later bundle is there but its install
        // has yet to start, leaves that bundle be.
        let mut late = ship(5, "early");
        let mut last = ship(6, "last of all");
        assert!(late.status().unwrap().success());
        assert!(last.status().unwrap().success());
        assert!(installed().ends_with("early\nlast of all\n"));

        // An installer whose shell is gone is waited for until it ends; a lock
        // nobody holds any more is not.
        let lock = home.path().join(".cache/croft/extension-install.lock");
        std::fs::create_dir(&lock).unwrap();
        let mut gone = crate::proc::command("true").spawn().unwrap();
        gone.wait().unwrap();
        let mut installer = crate::proc::command("sleep").arg("5").spawn().unwrap();
        let pids = format!("{}\n{}\n", gone.id(), installer.id());
        std::fs::write(lock.join("pid"), pids).unwrap();
        let mut next = ship(7, "again").spawn().unwrap();
        installer.wait().unwrap();
        assert!(installed().ends_with("last of all\n"), "it waited");
        assert!(next.wait().unwrap().success());
        assert!(installed().ends_with("again\n"));
        let left = home.path().join(".cache/croft").read_dir().unwrap().count();
        assert_eq!(left, 0);
    }

    #[test]
    fn a_remote_is_taken_for_what_it_says_it_is() {
        let triple = |said| parse_remote(said).unwrap().triple;
        assert_eq!(
            triple("Linux x86_64\nGNU/Linux\n"),
            "x86_64-unknown-linux-musl"
        );
        assert_eq!(triple("Darwin arm64\n\n"), "aarch64-apple-darwin");
        assert_eq!(triple("Linux aarch64\nAndroid\n"), "aarch64-linux-android");
        assert_eq!(triple("FreeBSD amd64\nFreeBSD\n"), "FreeBSD amd64");
        assert_eq!(parse_remote(""), None);
        let remote = parse_remote("Linux x86_64\nGNU/Linux\nown mine\nabc lite\n").unwrap();
        assert_eq!(remote.extensions["mine"], None);
        assert_eq!(remote.extensions["lite"].as_deref(), Some("abc"));
    }

    /// An extension goes to a remote once, not over the user's own there, and
    /// again when it changed here or did not arrive.
    #[test]
    fn extensions_are_sent_once_each() {
        let tmp = tempfile::tempdir().unwrap();
        let (bin, home) = (tmp.path().join("bin"), tmp.path().join("home"));
        let remote_bin = home.join(".cargo/bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&remote_bin).unwrap();
        let mine = home.join(".config/croft/extensions/mine");
        std::fs::create_dir_all(&mine).unwrap();
        std::fs::write(mine.join("extension.toml"), "").unwrap();
        super::super::tests::fake_ssh(&bin, &home);
        crate::proc::stand_in_script(
            &bin,
            "rsync",
            &format!(
                "for a; do from=$to; to=$a; done\ncp \"$from\" '{}'/\"${{to#*:}}\"\n",
                home.display()
            ),
        );
        // The remote's croft: `extension install FILE` notes what is in it.
        let croft = remote_bin.join("croft");
        let help = "#!/bin/sh\n[ \"$3\" = --help ] && exec echo ' --keep-disabled'\n";
        let works = format!("{help}cat \"$4\" >> \"$HOME/installed\"\n");
        let write_croft = |script: &str| {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::write(&croft, script).unwrap();
            std::fs::set_permissions(&croft, std::fs::Permissions::from_mode(0o700)).unwrap();
        };
        let state = tmp.path().join("state.json");
        let send_as = |asked: bool, extensions: &[(&str, &str)]| {
            let extensions: Vec<_> = extensions
                .iter()
                .map(|(id, sha)| (id.to_string(), sha.to_string()))
                .collect();
            let mut said = Vec::new();
            push_extensions(
                "box",
                &tmp.path().join("ctl"),
                &|| extensions.clone(),
                &state,
                &|id, triple, only| {
                    anyhow::ensure!(id != "gone", "the extension index has no 'gone'");
                    anyhow::ensure!(only.is_none_or(|sha| sha == "3"), "another version");
                    assert_eq!(Some(triple), crate::ext_payload::host_triple());
                    Ok(format!("{id};").into_bytes())
                },
                asked,
                &mut |line| said.push(line),
            );
            said.join("\n")
        };
        let send = |extensions: &[(&str, &str)]| send_as(false, extensions);
        let installed = || std::fs::read_to_string(home.join("installed")).unwrap_or_default();

        let said = send(&[("lite", "1")]);
        assert!(said.contains("cannot add lite yet"), "no croft: {said}");
        write_croft(&format!("{help}echo 'needs a newer croft' >&2\nexit 1\n"));
        let said = send(&[("lite", "1")]);
        assert!(
            said.contains("'lite' on box: needs a newer croft"),
            "{said}"
        );

        write_croft(&works);
        let said = send(&[("gone", "1"), ("lite", "1"), ("mine", "1")]);
        assert!(said.contains("the extension index has no 'gone'"), "{said}");
        assert!(said.contains("left 'mine' alone"), "{said}");
        assert_eq!(installed(), "lite;");
        assert_eq!(send(&[("lite", "1")]), "", "it was sent");
        send(&[("lite", "2")]);
        assert_eq!(installed(), "lite;lite;", "another version");

        // Croft added it there as well: the same one is left, and another gives
        // way only to the version this machine has.
        let lite = home.join(".config/croft/extensions/lite");
        std::fs::create_dir_all(&lite).unwrap();
        std::fs::write(lite.join("extension.toml"), "lite").unwrap();
        let sha = crate::net::sha256_hex(b"lite");
        std::fs::write(lite.join(".croft-added"), format!("{sha}\n")).unwrap();
        assert_eq!(send(&[("lite", &sha)]), "");
        assert_eq!(send(&[("lite", &sha)]), "");
        assert!(send(&[("lite", "4")]).contains("another version"));
        assert_eq!(installed(), "lite;lite;");
        send(&[("lite", "3")]);
        assert_eq!(installed(), "lite;lite;lite;");

        // A remote with its config elsewhere is looked at there.
        let elsewhere = tmp.path().join("xdg");
        let moved = elsewhere.join("croft/extensions");
        std::fs::create_dir_all(&moved).unwrap();
        std::fs::rename(&lite, moved.join("lite")).unwrap();
        crate::proc::stand_in_script(
            &bin,
            "ssh",
            &super::super::tests::fake_ssh_body(&home).replace(
                "HOME=",
                &format!("XDG_CONFIG_HOME='{}' HOME=", elsewhere.display()),
            ),
        );
        assert!(send(&[("lite", "5")]).contains("another version"));

        // Without rsync the bundle goes through ssh.
        crate::proc::stand_in_script(&bin, "rsync", "echo 'no rsync' >&2\nexit 127\n");
        let said = send(&[("big", "1")]);
        assert_eq!(said, "Extensions: added 'big' on box");
        assert!(installed().ends_with("lite;big;"), "{}", installed());
        let left = home.join(".cache/croft").read_dir().unwrap().count();
        assert_eq!(left, 0, "nothing stays behind");

        // An install nobody saw the end of may have arrived and been removed
        // since, so only a user who asks has it sent again.
        write_croft(&format!("{works}kill -9 $$\n"));
        assert!(send(&[("cut", "1")]).contains("could not add 'cut'"));
        write_croft(&works);
        let before = installed();
        let said = send(&[("cut", "1")]);
        assert!(said.contains("left 'cut' out"), "{said}");
        assert_eq!(installed(), before);
        let said = send_as(true, &[("cut", "1")]);
        assert_eq!(said, "Extensions: added 'cut' on box");
        assert_eq!(send(&[("cut", "1")]), "");

        // What cannot be noted is not installed.
        std::fs::remove_file(&state).unwrap();
        std::fs::create_dir_all(state.join("full")).unwrap();
        let before = installed();
        let said = send(&[("lite", "3")]);
        assert!(said.contains("could not be noted"), "{said}");
        assert_eq!(installed(), before);
    }

    /// A second send to a host waits for the first to install and be noted; one
    /// to another host does not.
    #[test]
    fn sends_to_one_host_do_not_overlap() {
        use std::sync::mpsc::RecvTimeoutError;
        let tmp = tempfile::tempdir().unwrap();
        let state = tmp.path().join("sync/state.json");
        let first = lock_host(&state, "box", Duration::ZERO).unwrap();
        thread::scope(|scope| {
            let (tell, told) = std::sync::mpsc::channel();
            for host in ["box", "other"] {
                let (tell, state) = (tell.clone(), &state);
                scope.spawn(move || {
                    let extensions = || {
                        tell.send(host).unwrap();
                        Vec::new()
                    };
                    let bundle: Bundle = &|_, _, _| anyhow::bail!("nothing to send");
                    push_extensions(
                        host,
                        Path::new(""),
                        &extensions,
                        state,
                        bundle,
                        false,
                        &mut |_| {},
                    );
                });
            }
            let long = Duration::from_secs(20);
            assert_eq!(told.recv_timeout(long), Ok("other"));
            let waited = told.recv_timeout(Duration::from_millis(200));
            assert_eq!(waited, Err(RecvTimeoutError::Timeout));
            drop(first);
            assert_eq!(told.recv_timeout(long), Ok("box"));
        });
    }

    /// Only what croft added from the index and the user has on is sent.
    #[test]
    fn the_users_own_and_disabled_extensions_stay_here() {
        let tmp = tempfile::tempdir().unwrap();
        let _cache = crate::paths::CacheDirForThisTestThread::set(&tmp.path().join("cache"));
        let source = crate::mcp::registry_index::CODEQL_MANIFEST;
        crate::mcp::registry_index::cache_index_for_test(&[source]);
        let dir = tmp.path().join("extensions");
        for (id, source) in [
            ("codeql", source.to_string()),
            ("mine", source.replace("id = \"codeql\"", "id = \"mine\"")),
        ] {
            std::fs::create_dir_all(dir.join(id)).unwrap();
            std::fs::write(dir.join(id).join("extension.toml"), source).unwrap();
        }
        let sha256 = crate::net::sha256_hex(source.as_bytes());
        assert_eq!(sendable(&dir), [(String::from("codeql"), sha256)]);
        crate::prefs::set_extension_disabled_in(tmp.path(), "codeql", true).unwrap();
        assert!(sendable(&dir).is_empty());
    }
}
