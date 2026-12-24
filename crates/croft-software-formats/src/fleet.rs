//! Running one command across several hosts and comparing what came back
//! (#363).
//!
//! Broadcast typing already covers "type once"; this is the other half —
//! laying the outputs side by side and saying what differs. The comparison
//! is the whole value, because reading ten near-identical `uname -r` outputs
//! by eye is exactly the task a person is worst at.
//!
//! # What "the reference" means
//!
//! Diff mode needs something to diff against, and the useful default is the
//! output MOST hosts produced — the fleet's normal, so the tiles that light
//! up are the exceptions. Not the first host: that makes the answer depend
//! on the order hosts happen to be listed in, so the same fleet in a
//! different order would highlight a different set.
//!
//! A tie is broken by picking neither. With 2-and-2 there is no majority and
//! no honest "normal" to compare against, so saying so beats choosing one
//! arbitrarily and painting half the fleet as deviant.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// A remote command's exit is known only when its client returned a status.
/// In particular, output mentioning a timeout or cancellation is just text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostStatus {
    Running,
    Exited(i32),
    Failed,
    TimedOut,
    Cancelled,
}

impl HostStatus {
    pub fn label(self) -> String {
        match self {
            Self::Running => String::from("running…"),
            Self::Exited(code) => format!("exit {code}"),
            Self::Failed => String::from("failed"),
            Self::TimedOut => String::from("timed out"),
            Self::Cancelled => String::from("cancelled"),
        }
    }
}

/// What one host returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostResult {
    pub host: String,
    /// Combined stdout+stderr, as the tile shows it.
    pub output: String,
    pub status: HostStatus,
    /// Wall-clock time from spawn to exit (or to the deadline).
    pub elapsed: Duration,
}

impl HostResult {
    /// Whether this host answered successfully.
    ///
    /// A non-zero exit is a FAILURE for fleet purposes even though its
    /// output may be perfectly good: the point of the summary is to say
    /// which hosts to look at, and one that errored is one to look at.
    pub fn ok(&self) -> bool {
        self.status == HostStatus::Exited(0)
    }
}

/// How a fleet run turned out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FleetSummary {
    /// Hosts whose output matches the reference.
    pub identical: usize,
    /// Hosts that succeeded but returned something else.
    pub differ: usize,
    /// An error is distinct from a deadline or an explicit cancellation.
    pub failed: usize,
    pub timed_out: usize,
    pub cancelled: usize,
}

impl FleetSummary {
    /// The header line: `7 identical · 2 differ · 1 failed`.
    ///
    /// Zero counts are omitted rather than shown as `0 failed`, because a
    /// clean run should read as clean at a glance instead of making the
    /// reader parse three numbers to discover two are zero.
    pub fn line(&self) -> String {
        let mut parts = Vec::new();
        if self.identical > 0 {
            parts.push(format!("{} identical", self.identical));
        }
        if self.differ > 0 {
            parts.push(format!("{} differ", self.differ));
        }
        if self.failed > 0 {
            parts.push(format!("{} failed", self.failed));
        }
        if self.timed_out > 0 {
            parts.push(format!("{} timed out", self.timed_out));
        }
        if self.cancelled > 0 {
            parts.push(format!("{} cancelled", self.cancelled));
        }
        if parts.is_empty() {
            return String::from("no hosts");
        }
        parts.join(" \u{b7} ")
    }
}

/// The output most successful hosts returned, or `None` when no single
/// output leads.
///
/// A PLURALITY, not a majority: with `x,x,y,z` the winner has 2 of 4, and
/// that is the right answer — the two odd hosts are still the exceptions.
/// Only an exact TIE at the top yields `None`.
///
/// Only SUCCESSFUL hosts vote. A failing host's output is usually an error
/// message, and letting three identical `Permission denied` results become
/// the reference would paint every working host as the deviant one.
pub fn reference_output(results: &[HostResult]) -> Option<&str> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for r in results.iter().filter(|r| r.ok()) {
        *counts.entry(r.output.as_str()).or_default() += 1;
    }
    let best = counts.values().copied().max()?;
    // A tie means no majority: with 2-and-2 there is no honest "normal", and
    // choosing one would paint half the fleet as deviant on the strength of
    // nothing. `BTreeMap` order would make that choice deterministic, which
    // is worse — a stable wrong answer looks like a considered one.
    let winners = counts.values().filter(|&&c| c == best).count();
    if winners > 1 {
        return None;
    }
    counts
        .into_iter()
        .find(|&(_, c)| c == best)
        .map(|(out, _)| out)
}

/// Count the run against `reference`.
pub fn summarise(results: &[HostResult], reference: Option<&str>) -> FleetSummary {
    let mut s = FleetSummary {
        identical: 0,
        differ: 0,
        failed: 0,
        timed_out: 0,
        cancelled: 0,
    };
    for r in results {
        if r.status == HostStatus::TimedOut {
            s.timed_out += 1;
        } else if r.status == HostStatus::Cancelled {
            s.cancelled += 1;
        } else if !r.ok() {
            s.failed += 1;
        } else if Some(r.output.as_str()) == reference {
            s.identical += 1;
        } else {
            s.differ += 1;
        }
    }
    s
}

/// The ssh argv for running `command` on `host` non-interactively.
///
/// `-n` because stdin belongs to croft, not to the remote command: without
/// it a fleet run reads the terminal the user is typing into, and the hosts
/// race each other for the keystrokes. Same reason `remote.rs` passes it.
///
/// Force a remote terminal so disconnecting hangs up its foreground process
/// group. Redirect remote stdin explicitly because SSH cannot send EOF to a
/// terminal. Suppress the normal per-host connection-closed footer, which
/// would otherwise make two identical outputs look different.
///
/// Detached jobs and programs ignoring the hangup may still run. Never
/// describe an SSH timeout as a confirmed exit of the remote program.
///
/// `BatchMode=yes` so a host that wants a password FAILS rather than hanging
/// on a prompt nobody can see — a timeout the user waits out is worse than
/// an error they can act on.
///
/// `StrictHostKeyChecking=yes` — a host with no `known_hosts` entry FAILS
/// rather than being trusted on sight.
///
/// `accept-new` was the first choice and is wrong here specifically because
/// this is a fleet. A single interactive `ssh` shows the user a fingerprint
/// and asks; a fleet run shows nobody anything, so `accept-new` would
/// silently trust a first-contact key on every unknown host at once — and an
/// attacker impersonating one of them receives the command the user typed.
/// Failing costs one `ssh host` to establish the key, done deliberately and
/// with the fingerprint on screen, which is where that decision belongs.
pub fn fleet_ssh_args(host: &str, command: &str) -> Vec<String> {
    vec![
        String::from("-n"),
        String::from("-tt"),
        String::from("-o"),
        String::from("LogLevel=ERROR"),
        String::from("-o"),
        String::from("BatchMode=yes"),
        String::from("-o"),
        String::from("StrictHostKeyChecking=yes"),
        String::from(host),
        String::from("--"),
        format!(
            "exec /bin/sh -c {} </dev/null",
            quote_posix_and_fish(command)
        ),
    ]
}

/// Quote `s` as one argument decoded identically by POSIX shells (`sh`,
/// `bash`, `zsh`) and `fish` (where `\` escapes inside single quotes): keep
/// runs without `'` or `\` single-quoted and emit `\'` / `\\` outside quotes.
fn quote_posix_and_fish(s: &str) -> String {
    if s.is_empty() {
        return String::from("''");
    }
    let mut out = String::with_capacity(s.len() + 2);
    let mut rest = s;
    while !rest.is_empty() {
        match rest.find(['\'', '\\']) {
            Some(0) => {
                let ch = rest.as_bytes()[0] as char;
                out.push('\\');
                out.push(ch);
                rest = &rest[1..];
            }
            Some(idx) => {
                out.push('\'');
                out.push_str(&rest[..idx]);
                out.push('\'');
                rest = &rest[idx..];
            }
            None => {
                out.push('\'');
                out.push_str(rest);
                out.push('\'');
                break;
            }
        }
    }
    out
}

/// Split a fleet request into the hosts it names and the command to run.
///
/// The syntax is `host,host,host: command` — the fleet FIRST, because
/// choosing who to run on is the decision, and a user typing left to right
/// should have to make it before writing anything that could execute.
///
/// `Err` when no host list is given. That refusal is the point: without it
/// "Fleet Run" means "run on every host in your ~/.ssh/config", which on an
/// ordinary machine is every remote you have ever configured — a live
/// production box beside a `github.com` entry that is not a shell host at
/// all. A prompt asking you to confirm a list you cannot see is not consent,
/// so the fleet has to be named rather than defaulted.
///
/// `*` is the explicit way to say "all of them", so the broadcast is still
/// available to someone who means it.
///
/// A name is looked up as a saved group first and a host second (#363), so a
/// group named after a host cannot silently shadow it — the group wins, and
/// naming one after a host is the user's own doing.
///
/// Expansion is one level:
/// a group listing another group's name resolves that entry as a host and
/// fails the unknown-host check below, rather than recursing. Nesting would
/// need cycle detection to be safe, and there is no case for it yet.
///
/// Every expanded name still goes through the same known-host check as a
/// typed one. That is the property worth keeping: a group is a shorthand for
/// hosts croft already knows, never a way to name a machine that is not in
/// `~/.ssh/config`.
#[cfg(test)]
pub fn parse_request_with_groups<'a>(
    input: &str,
    known: &'a [String],
    groups: &std::collections::BTreeMap<String, Vec<String>>,
) -> Result<(Vec<&'a String>, String), RequestError> {
    let (hosts, command, _) = parse_request_with_timeout(input, known, groups)?;
    Ok((hosts, command))
}

/// Strip an optional trailing `[timeout]` suffix from a fleet host spec
/// (`box1, box2 [60s]` → `("box1, box2", Some("60s"))`).
pub fn strip_timeout_suffix(spec: &str) -> (&str, Option<&str>) {
    let trimmed = spec.trim();
    if let Some(without_close) = trimmed.strip_suffix(']')
        && let Some(open) = without_close.rfind('[')
    {
        let hosts = without_close[..open].trim_end();
        let token = without_close[open + 1..].trim();
        return (hosts, Some(token));
    }
    (trimmed, None)
}

/// Parse a per-run timeout token inside `[...]` (#1040): `60s`, `2m`, `1h`,
/// bare seconds (`45`), or `0` / `0s` / `none` / `off` for no deadline.
fn parse_timeout_token(raw: &str) -> Result<Duration, RequestError> {
    let tok = raw.trim();
    if tok.is_empty() {
        return Err(RequestError::InvalidTimeout(raw.to_string()));
    }
    if tok.eq_ignore_ascii_case("none") || tok.eq_ignore_ascii_case("off") {
        return Ok(Duration::ZERO);
    }
    let (digits, mult) = if let Some(n) = tok.strip_suffix(['s', 'S']) {
        (n, 1u64)
    } else if let Some(n) = tok.strip_suffix(['m', 'M']) {
        (n, 60u64)
    } else if let Some(n) = tok.strip_suffix(['h', 'H']) {
        (n, 3600u64)
    } else {
        (tok, 1u64)
    };
    let count: u64 = digits
        .parse()
        .map_err(|_| RequestError::InvalidTimeout(raw.to_string()))?;
    if count == 0 {
        return Ok(Duration::ZERO);
    }
    let secs = count
        .checked_mul(mult)
        .filter(|&s| s <= 86_400)
        .ok_or_else(|| RequestError::InvalidTimeout(raw.to_string()))?;
    Ok(Duration::from_secs(secs))
}

/// Like [`parse_request_with_groups`], also parsing an optional per-run
/// timeout suffix (`box1, box2 [60s]: cmd`, `*[2m]: cmd`, `box1 [0]: cmd`).
/// The third return value is `None` when no bracketed timeout was written,
/// and a duration of zero explicitly disables the deadline.
pub fn parse_request_with_timeout<'a>(
    input: &str,
    known: &'a [String],
    groups: &std::collections::BTreeMap<String, Vec<String>>,
) -> Result<(Vec<&'a String>, String, Option<Duration>), RequestError> {
    let (spec_raw, command) = split_request(input).ok_or(RequestError::Syntax)?;
    let command = command.trim();
    if command.is_empty() {
        return Err(RequestError::Syntax);
    }
    let (spec, timeout_tok) = strip_timeout_suffix(spec_raw);
    let timeout_override = timeout_tok.map(parse_timeout_token).transpose()?;
    let spec = spec.trim();
    if spec == "*" {
        // Every ssh host: `*` has always meant ~/.ssh/config, and a local
        // shell or container joining it unasked would change what the same
        // request runs on.
        let hosts: Vec<&String> = known.iter().filter(|k| !is_local_target(k)).collect();
        return Ok((hosts, command.to_string(), timeout_override));
    }
    let mut hosts = Vec::new();
    for name in spec.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        // A group expands to the names it holds; anything else is one name.
        let group = groups.iter().find(|(g, _)| g.eq_ignore_ascii_case(name));
        let members: Vec<&str> = match group {
            Some((_, members)) => members.iter().map(String::as_str).collect(),
            None => vec![name],
        };
        // A group that resolves to nothing REFUSES rather than contributing
        // nothing. Silently, `web,db1: cmd` with an empty `web` would run on
        // db1 alone - the user believes they addressed a fleet and addressed
        // one box, which is the harm the unknown-host check below exists to
        // prevent. Every other refusal in this function is loud.
        if members.is_empty() {
            return Err(RequestError::EmptyGroup(name.to_string()));
        }
        for member in members {
            // Only hosts croft actually knows: a typo must not become an ssh
            // attempt against a hostname the user never configured, and a
            // group cannot smuggle one past that check either.
            let found = known
                .iter()
                .find(|k| k.eq_ignore_ascii_case(member))
                .ok_or_else(|| RequestError::UnknownHost {
                    name: member.to_string(),
                    group: group.map(|(g, _)| g.clone()),
                })?;
            if !hosts.contains(&found) {
                hosts.push(found);
            }
        }
    }
    if hosts.is_empty() {
        return Err(RequestError::Syntax);
    }
    Ok((hosts, command.to_string(), timeout_override))
}

/// Why a fleet request was refused (#1301).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    /// Not `hosts: command`: no separator, no host named, or no command.
    Syntax,
    /// A name that is not a known target, typed or listed in `group`.
    UnknownHost { name: String, group: Option<String> },
    /// A saved group with no members.
    EmptyGroup(String),
    /// A bracketed `[timeout]` that could not be parsed (#1040).
    InvalidTimeout(String),
}

impl RequestError {
    /// The status-bar line for this refusal. `known` is every target the
    /// request could name.
    pub fn message(&self, known: &[String]) -> String {
        match self {
            RequestError::Syntax => {
                // `*` runs on the ssh hosts only, so that is what it counts.
                let ssh: Vec<&String> = known.iter().filter(|k| !is_local_target(k)).collect();
                match (ssh.first(), known.first()) {
                    (Some(first), _) => format!(
                        "Fleet run needs 'hosts: command' — e.g. '{first}: uptime', or '*: uptime' for all {}",
                        ssh.len()
                    ),
                    (None, Some(first)) => {
                        format!("Fleet run needs 'hosts: command' — e.g. '{first}: uptime'")
                    }
                    (None, None) => String::from("Fleet run needs 'hosts: command'"),
                }
            }
            RequestError::UnknownHost { name, group } => {
                let place = match group {
                    Some(g) => format!("\"{name}\" in group \"{g}\""),
                    None => format!("\"{name}\""),
                };
                let mut msg = format!(
                    "Fleet run: {place} is not in ~/.ssh/config (or localhost / docker:<name>)"
                );
                if let Some(close) = closest_target(name, known) {
                    msg.push_str(&format!(" — did you mean \"{close}\"?"));
                }
                msg
            }
            RequestError::EmptyGroup(g) => format!("Fleet run: group \"{g}\" has no hosts"),
            RequestError::InvalidTimeout(t) => format!(
                "Fleet run: invalid timeout \"[{t}]\" — use e.g. [60s], [2m], or [0] for no limit"
            ),
        }
    }
}

/// The known target a mistyped `name` most likely meant: the nearest by
/// edit distance (a swap of two neighbours counts as one edit), within a
/// quarter of the name's length and at least one edit. `None` when nothing
/// is that close, so an unrelated name gets no guess.
fn closest_target<'a>(name: &str, known: &'a [String]) -> Option<&'a String> {
    let name: Vec<char> = name.to_lowercase().chars().collect();
    let limit = (name.len() / 4).max(1);
    known
        .iter()
        .map(|k| {
            (
                edit_distance(&name, &k.to_lowercase().chars().collect::<Vec<_>>()),
                k,
            )
        })
        .filter(|(d, _)| *d <= limit)
        .min_by_key(|(d, _)| *d)
        .map(|(_, k)| k)
}

/// Optimal string alignment distance: insertions, deletions, substitutions
/// and adjacent transpositions each cost one.
fn edit_distance(a: &[char], b: &[char]) -> usize {
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            d[i][j] = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

/// Split `hosts: command` at the colon that ends the host list. A colon that
/// only closes a `docker:` prefix (`docker:web: uptime`) belongs to the
/// target, not to the separator.
pub fn split_request(input: &str) -> Option<(&str, &str)> {
    let mut from = 0;
    while let Some(i) = input[from..].find(':').map(|i| i + from) {
        let token_start = input[..i].rfind(',').map_or(0, |c| c + 1);
        if input[token_start..i].trim() == "docker" {
            from = i + 1;
            continue;
        }
        return Some((&input[..i], &input[i + 1..]));
    }
    None
}

/// Whether a fleet target runs on this machine rather than over ssh:
/// `localhost`, or a container as `docker:<name>` (#363).
pub fn is_local_target(target: &str) -> bool {
    target == "localhost"
        || target
            .strip_prefix("docker:")
            .is_some_and(|n| !n.is_empty())
}

/// The local targets a fleet `request` may name besides ssh hosts:
/// `localhost`, and every `docker:<name>` the request or one of `groups`
/// names. Containers are not listed with `docker ps`: that waits on the
/// Docker daemon, and a hung daemon would freeze the editor before the run
/// even started. A container that does not exist fails in its own result,
/// with docker's message.
pub fn local_targets_in(
    request: &str,
    groups: &std::collections::BTreeMap<String, Vec<String>>,
) -> Vec<String> {
    let mut out = vec![String::from("localhost")];
    let spec = split_request(request).map_or("", |(spec, _)| strip_timeout_suffix(spec).0);
    let named = spec
        .split(',')
        .chain(groups.values().flatten().map(String::as_str))
        .map(str::trim)
        .filter(|n| n.strip_prefix("docker:").is_some_and(|c| !c.is_empty()));
    for n in named {
        if !out.iter().any(|o| o == n) {
            out.push(n.to_string());
        }
    }
    out
}

/// The program and arguments that run `command` on `target`: ssh for a
/// host, `sh -c` for `localhost`, `docker exec` for `docker:<name>`.
pub fn target_command(target: &str, command: &str) -> (String, Vec<String>) {
    if target == "localhost" {
        return (
            String::from("sh"),
            vec![String::from("-c"), command.to_string()],
        );
    }
    if let Some(name) = target.strip_prefix("docker:").filter(|n| !n.is_empty()) {
        return (
            String::from("docker"),
            ["exec", name, "sh", "-c", command]
                .into_iter()
                .map(String::from)
                .collect(),
        );
    }
    (String::from("ssh"), fleet_ssh_args(target, command))
}

/// How `output` differs from the reference, line by line and in order:
/// `+ line` for what the host printed that the reference lacks, `- line`
/// for a reference line the host's output is missing. Both sides, so a
/// host that dropped a line says which one, not only that it differs.
pub fn differing_lines(reference: &str, output: &str) -> Vec<String> {
    use crate::diff::{DiffRow, build_diff_rows};
    let old: Vec<String> = reference.lines().map(str::to_string).collect();
    let new: Vec<String> = output.lines().map(str::to_string).collect();
    let mut out = Vec::new();
    for row in build_diff_rows(&old, &new) {
        match row {
            DiffRow::Equal { .. } => {}
            DiffRow::Removed { left } => out.push(format!("- {}", old[left])),
            DiffRow::Added { right } => out.push(format!("+ {}", new[right])),
            DiffRow::Replaced { left, right } => {
                out.push(format!("- {}", old[left]));
                out.push(format!("+ {}", new[right]));
            }
        }
    }
    out
}

/// Short human-readable timeout label (`10s`, `2m`, `300ms`).
pub fn format_duration_short(d: Duration) -> String {
    let secs = d.as_secs();
    if secs == 0 && d.subsec_millis() > 0 {
        format!("{}ms", d.as_millis())
    } else if secs >= 60 && secs.is_multiple_of(60) && d.subsec_millis() == 0 {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// Run `command` on every host in parallel, one thread each.
///
/// Parallel because the whole point is comparing a fleet: serially, ten
/// hosts at a two-second timeout is twenty seconds of staring, and one
/// unreachable host holds every other result behind it. The issue's own
/// criterion says a timing-out host must not delay the others.
///
/// The timeout is enforced by ssh's `ConnectTimeout` plus a wall-clock
/// deadline on the join, so a host that connects and then hangs is bounded
/// too — `ConnectTimeout` alone only covers the handshake.
#[cfg(any(test, feature = "test-hooks"))]
pub fn run_on_hosts(hosts: &[String], command: &str, timeout: Duration) -> Vec<HostResult> {
    run_on_hosts_stoppable(hosts, command, Some(timeout), None)
}

/// Run `command` across `hosts` in parallel, with an optional per-host
/// deadline (`None` = no limit) and an optional cancellation flag (#1040).
pub fn run_on_hosts_stoppable(
    hosts: &[String],
    command: &str,
    timeout: Option<Duration>,
    unwanted: Option<Arc<AtomicBool>>,
) -> Vec<HostResult> {
    let (tx, rx) = std::sync::mpsc::channel();
    for (idx, host) in hosts.iter().enumerate() {
        let tx = tx.clone();
        let host = host.clone();
        let command = command.to_string();
        let flag = unwanted.clone();
        std::thread::spawn(move || {
            // Keyed by REQUEST INDEX, not host name. Two entries naming the
            // same host would otherwise collide in the collection: the second
            // reply overwrites the first, one slot consumes it, and the other
            // is filled in as a timeout — so a host that answered fine is
            // reported red and the surviving result is whichever thread was
            // SLOWER. The index makes duplicates independent.
            let _ = tx.send((idx, run_one_with(&host, &command, timeout, flag.as_deref())));
        });
    }
    drop(tx);

    let hard_deadline = timeout.and_then(|t| {
        std::time::Instant::now().checked_add(t.saturating_add(Duration::from_secs(2)))
    });
    let mut cancel_deadline: Option<std::time::Instant> = None;
    let mut got: Vec<Option<HostResult>> = (0..hosts.len()).map(|_| None).collect();
    let mut filled = 0usize;
    while filled < hosts.len() {
        if unwanted.as_ref().is_some_and(|u| u.load(Ordering::Relaxed)) && cancel_deadline.is_none()
        {
            cancel_deadline = Some(std::time::Instant::now() + Duration::from_secs(2));
        }
        let deadline = match (hard_deadline, cancel_deadline) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let wait = match deadline {
            Some(d) => {
                let left = d.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                left.min(Duration::from_millis(100))
            }
            None => Duration::from_millis(100),
        };
        match rx.recv_timeout(wait) {
            Ok((idx, r)) => {
                if got.get(idx).is_some_and(Option::is_none) {
                    got[idx] = Some(r);
                    filled += 1;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let was_cancelled = unwanted.as_ref().is_some_and(|u| u.load(Ordering::Relaxed));
    // A host that never reported still gets a tile: a fleet view that
    // silently drops one is worse than one showing it red, because the user
    // counts tiles to know the run was complete.
    got.into_iter()
        .zip(hosts)
        .map(|(r, h)| {
            r.unwrap_or_else(|| HostResult {
                host: h.clone(),
                output: format_stop_note(was_cancelled, timeout, h != "localhost"),
                status: if was_cancelled {
                    HostStatus::Cancelled
                } else {
                    HostStatus::TimedOut
                },
                elapsed: Duration::ZERO,
            })
        })
        .collect()
}

/// One host's run, killed if it outlives `timeout` or is cancelled.
fn run_one_with(
    host: &str,
    command: &str,
    timeout: Option<Duration>,
    unwanted: Option<&AtomicBool>,
) -> HostResult {
    let started = std::time::Instant::now();
    let mut result = run_one_untimed(host, command, timeout, unwanted);
    result.elapsed = started.elapsed();
    result
}

fn run_one_untimed(
    host: &str,
    command: &str,
    timeout: Option<Duration>,
    unwanted: Option<&AtomicBool>,
) -> HostResult {
    let (program, mut args) = target_command(host, command);
    if program == "ssh" {
        let secs = timeout.map_or(15, |t| t.as_secs().clamp(1, 30));
        let mut with_timeout = vec![String::from("-o"), format!("ConnectTimeout={secs}")];
        with_timeout.append(&mut args);
        args = with_timeout;
    }
    let mut cmd = crate::proc::command(&program);
    cmd.args(&args);
    run_killable_with(cmd, &program, host, timeout, unwanted)
}

/// The most of each of a command's outputs a tile keeps: far past anything
/// a tile shows, there only so a command that never stops printing cannot
/// fill croft's memory before its deadline.
const OUTPUT_CAP: usize = 1 << 30;

fn combine_output(stdout: &crate::proc::Kept, stderr: &crate::proc::Kept) -> String {
    let mut text = stdout.text().trim_end().to_string();
    let err = stderr.text();
    let err = err.trim_end();
    if !err.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(err);
    }
    text
}

fn format_stop_note(cancelled: bool, timeout: Option<Duration>, remote: bool) -> String {
    let lead = if cancelled {
        String::from("cancelled")
    } else if let Some(limit) = timeout {
        format!("timed out after {}", format_duration_short(limit))
    } else {
        String::from("timed out")
    };
    if remote {
        format!("{lead} (command may still be running on the host)")
    } else {
        lead
    }
}

fn append_stop_note(partial: String, note: String) -> String {
    if partial.is_empty() {
        note
    } else {
        format!("{partial}\n\u{2014} {note}")
    }
}

/// Run `cmd` (`program`, for messages) for `host`, collecting stdout and
/// stderr, and kill it if it outlives `timeout`.
#[cfg(test)]
fn run_killable(
    cmd: std::process::Command,
    program: &str,
    host: &str,
    timeout: Duration,
) -> HostResult {
    run_killable_with(cmd, program, host, Some(timeout), None)
}

/// Run `cmd` (`program`, for messages) for `host`, collecting stdout and
/// stderr, killing its process group on timeout or cancellation while keeping
/// whatever output already arrived (#1040).
fn run_killable_with(
    mut cmd: std::process::Command,
    program: &str,
    host: &str,
    timeout: Option<Duration>,
    unwanted: Option<&AtomicBool>,
) -> HostResult {
    let result = |output: String, status| HostResult {
        host: host.to_string(),
        output: if program == "ssh" && output.contains("\r\n") {
            output.replace("\r\n", "\n")
        } else {
            output
        },
        status,
        elapsed: Duration::ZERO,
    };
    let kept = crate::proc::Keep::All { cap: OUTPUT_CAP };
    let ran = crate::proc::Bounded {
        stdout: kept,
        stderr: kept,
        apart: crate::proc::Apart::Group,
        limit: timeout.unwrap_or(Duration::MAX),
        retry_busy: false,
    }
    .run_keeping_partial(&mut cmd, unwanted);
    let remote = program == "ssh" || program == "docker";
    match ran {
        Ok(ran) => {
            // stdout AND stderr: a command that failed usually said why on
            // stderr, and a tile showing an empty box for a failure tells
            // the user nothing they can act on.
            result(
                combine_output(&ran.stdout, &ran.stderr),
                ran.status
                    .code()
                    .map_or(HostStatus::Failed, HostStatus::Exited),
            )
        }
        Err(crate::proc::BoundedStop::TimedOut { stdout, stderr }) => {
            let partial = combine_output(&stdout, &stderr);
            let note = format_stop_note(false, timeout, remote);
            result(append_stop_note(partial, note), HostStatus::TimedOut)
        }
        Err(crate::proc::BoundedStop::Unwanted { stdout, stderr }) => {
            let partial = combine_output(&stdout, &stderr);
            let note = format_stop_note(true, timeout, remote);
            result(append_stop_note(partial, note), HostStatus::Cancelled)
        }
        Err(crate::proc::BoundedStop::Error(error)) => match error {
            crate::proc::RunError::Spawn(e) => {
                result(format!("could not run {program}: {e}"), HostStatus::Failed)
            }
            crate::proc::RunError::TimedOut => result(
                format_stop_note(false, timeout, remote),
                HostStatus::TimedOut,
            ),
            crate::proc::RunError::TooLong { cap, .. } => result(
                format!("{program} printed more than {} MiB", cap >> 20),
                HostStatus::Failed,
            ),
            crate::proc::RunError::Wait(e) | crate::proc::RunError::Pipe(e) => result(
                format!("could not wait on {program}: {e}"),
                HostStatus::Failed,
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn groups(pairs: &[(&str, &[&str])]) -> BTreeMap<String, Vec<String>> {
        pairs
            .iter()
            .map(|(g, m)| {
                (
                    (*g).to_string(),
                    m.iter().map(|h| (*h).to_string()).collect(),
                )
            })
            .collect()
    }

    fn refusal(input: &str, known: &[&str], g: &[(&str, &[&str])]) -> String {
        let known: Vec<String> = known.iter().map(|s| (*s).to_string()).collect();
        let err = parse_request_with_groups(input, &known, &groups(g)).expect_err("refused");
        err.message(&known)
    }

    fn r(host: &str, out: &str, exit: Option<i32>) -> HostResult {
        HostResult {
            host: String::from(host),
            output: String::from(out),
            status: exit.map_or(HostStatus::Failed, HostStatus::Exited),
            elapsed: Duration::ZERO,
        }
    }

    /// Local target classification, request splitting, target discovery, and per-target runners (#363).
    #[test]
    fn targets_split_and_runner_commands() {
        for (target, local) in [
            ("localhost", true),
            ("docker:web", true),
            ("docker:", false),
            ("db-1", false),
            ("localhost.example.com", false),
        ] {
            assert_eq!(is_local_target(target), local, "target {target:?}");
        }

        for (label, input, expected) in [
            ("plain host", "db-1: uptime", Some(("db-1", " uptime"))),
            (
                "docker prefix",
                "docker:web: uname -r",
                Some(("docker:web", " uname -r")),
            ),
            (
                "colon in command",
                "db-1, docker:web ,localhost: a:b",
                Some(("db-1, docker:web ,localhost", " a:b")),
            ),
            ("no command", "docker:web", None),
        ] {
            assert_eq!(split_request(input), expected, "{label}");
        }

        let g = groups(&[("web", &["docker:front", "db-1"])]);
        assert_eq!(
            local_targets_in("docker:api, localhost: uptime", &g),
            ["localhost", "docker:api", "docker:front"]
        );
        assert_eq!(
            local_targets_in("db-1: uptime", &BTreeMap::new()),
            ["localhost"]
        );
        assert_eq!(
            local_targets_in("docker:: uptime", &BTreeMap::new()),
            ["localhost"],
            "an empty container name is not a target"
        );

        let (p, a) = target_command("localhost", "uname -r");
        assert_eq!(p, "sh");
        assert_eq!(a, ["-c", "uname -r"]);

        let (p, a) = target_command("docker:web", "uname -r");
        assert_eq!(p, "docker");
        assert_eq!(a, ["exec", "web", "sh", "-c", "uname -r"]);

        let (p, a) = target_command("db-1", "uname -r");
        assert_eq!(p, "ssh");
        assert_eq!(a, fleet_ssh_args("db-1", "uname -r"));
    }

    /// The ssh invocation cannot steal the user's keyboard or hang on a
    /// password prompt.
    #[test]
    fn the_fleet_ssh_invocation_is_non_interactive() {
        let args = fleet_ssh_args("db-1", "uname -r");
        assert!(
            args.contains(&String::from("-n")),
            "without -n the remote command reads the terminal croft is using"
        );
        assert!(
            args.windows(2)
                .any(|w| w == ["-o", "BatchMode=yes"].map(String::from)),
            "a host wanting a password must fail, not hang: {args:?}"
        );
        // An UNKNOWN host must fail rather than be trusted on sight. A single
        // interactive ssh shows a fingerprint and asks; a fleet run shows
        // nobody anything, so `accept-new` would silently trust a first
        // contact on every unknown host at once.
        assert!(
            args.windows(2)
                .any(|w| w == ["-o", "StrictHostKeyChecking=yes"].map(String::from)),
            "a fleet must not auto-trust first-contact keys: {args:?}"
        );
        assert!(
            !args.iter().any(|a| a.contains("accept-new")),
            "accept-new trusts an unseen key with nobody watching: {args:?}"
        );
        // The command is one argument after `--`, so a command containing
        // spaces or a host-looking word cannot be read as another option.
        let tail: Vec<&String> = args.iter().skip_while(|a| *a != "--").collect();
        assert_eq!(tail.len(), 2, "exactly one command argument: {args:?}");
        assert_eq!(tail[1], "exec /bin/sh -c 'uname -r' </dev/null");
        assert!(args.iter().any(|a| a == "-tt"));
        assert!(args.iter().any(|a| a == "LogLevel=ERROR"));
        assert_eq!(quote_posix_and_fish(""), "''");
        assert_eq!(quote_posix_and_fish("echo '$HOME'"), r"'echo '\''$HOME'\'");
        assert_eq!(quote_posix_and_fish(r"a\b\"), r"'a'\\'b'\\");
    }

    /// The fleet must be explicitly named, `*` targets only ssh hosts, duplicates collapse, and bad requests refuse (#363).
    #[test]
    fn parse_request_hosts_wildcards_and_refusals() {
        let known: Vec<String> = ["web-1", "web-2", "db-1", "localhost", "docker:web"]
            .into_iter()
            .map(String::from)
            .collect();
        let empty = BTreeMap::new();
        let parse = |input: &str| {
            parse_request_with_groups(input, &known, &empty)
                .ok()
                .map(|(h, c)| (h.iter().map(|s| s.as_str()).collect::<Vec<_>>(), c))
        };

        assert_eq!(
            parse("web-1: uname -r"),
            Some((vec!["web-1"], String::from("uname -r")))
        );
        assert_eq!(
            parse("web-1,db-1: uptime"),
            Some((vec!["web-1", "db-1"], String::from("uptime")))
        );
        assert_eq!(
            parse("  WEB-2 , db-1 :  df -h  "),
            Some((vec!["web-2", "db-1"], String::from("df -h")))
        );
        assert_eq!(
            parse("db-1,db-1: uptime"),
            Some((vec!["db-1"], String::from("uptime"))),
            "a repeated host deduplicates"
        );
        // `*` covers every ssh host, excluding local targets; explicit local targets still parse.
        assert_eq!(
            parse("*: uptime"),
            Some((vec!["web-1", "web-2", "db-1"], String::from("uptime")))
        );
        assert_eq!(
            parse("localhost,docker:web: uptime"),
            Some((vec!["localhost", "docker:web"], String::from("uptime")))
        );

        for bad in [
            "uname -r",             // no fleet named at all
            ": uname -r",           // an empty fleet is not "everything"
            "web-1:",               // no command
            "web-1:   ",            // whitespace is no command
            "nosuchhost: uptime",   // a typo must not become an ssh attempt
            "web-1,nosuchhost: up", // one bad name refuses the whole run
            "",
        ] {
            assert_eq!(parse(bad), None, "must refuse: {bad:?}");
        }
    }

    /// Saved groups expand to their members, take precedence over same-named hosts, and reject unknown, empty, or recursive entries (#363).
    #[test]
    fn parse_request_group_expansion_and_safety() {
        let known: Vec<String> = ["web1", "web2", "db1"]
            .into_iter()
            .map(String::from)
            .collect();

        // A saved group expands to its members only, not the whole fleet.
        let g = groups(&[("web", &["web1", "web2"])]);
        let (hosts, cmd) = parse_request_with_groups("web: uname -r", &known, &g).expect("parsed");
        let names: Vec<&str> = hosts.iter().map(|h| h.as_str()).collect();
        assert_eq!(names, ["web1", "web2"]);
        assert_eq!(cmd, "uname -r");

        // A group named after a host takes precedence; without the group, the bare host works.
        let shadow = groups(&[("web1", &["web1", "web2"])]);
        let (hosts, _) =
            parse_request_with_groups("web1: uptime", &known, &shadow).expect("parsed");
        assert_eq!(
            hosts.len(),
            2,
            "the group named web1 expanded, not the host"
        );
        let (one, _) =
            parse_request_with_groups("web1: uptime", &known, &BTreeMap::new()).expect("parsed");
        let one_names: Vec<&str> = one.iter().map(|h| h.as_str()).collect();
        assert_eq!(one_names, ["web1"]);

        // Known-host check survives group expansion (with paired valid check).
        let smuggling = groups(&[("web", &["web1", "not-configured"])]);
        assert!(
            parse_request_with_groups("web: uname -r", &known, &smuggling).is_err(),
            "an unknown member refuses the whole request"
        );
        let ok_one = groups(&[("web", &["web1"])]);
        assert!(parse_request_with_groups("web: uname -r", &known, &ok_one).is_ok());

        // An empty group refuses both alone and mixed with a real host (with paired valid check).
        let empty = groups(&[("web", &[])]);
        assert!(parse_request_with_groups("web: uptime", &known, &empty).is_err());
        assert!(parse_request_with_groups("web,db1: uptime", &known, &empty).is_err());
        let (mixed, _) =
            parse_request_with_groups("web,db1: uptime", &known, &ok_one).expect("parsed");
        assert_eq!(mixed.len(), 2);

        // Expansion is one level: self-referential and mutual groups terminate at unknown-host.
        let looped = groups(&[("web", &["web"])]);
        assert!(parse_request_with_groups("web: uptime", &known, &looped).is_err());
        let mutual = groups(&[("a", &["b"]), ("b", &["a"])]);
        assert!(parse_request_with_groups("a: uptime", &known, &mutual).is_err());
    }

    /// Refusal messages name unknown hosts with edit-distance suggestions, group errors, and ssh-only syntax hints (#1301).
    #[test]
    fn request_refusal_messages_and_suggestions() {
        let known: Vec<String> = ["box", "localhost"].into_iter().map(String::from).collect();
        assert_eq!(
            parse_request_with_groups("box, localhost, lcoalhost: uptime", &known, &groups(&[])),
            Err(RequestError::UnknownHost {
                name: String::from("lcoalhost"),
                group: None,
            })
        );
        assert_eq!(
            refusal(
                "box, localhost, lcoalhost: uptime",
                &["box", "localhost"],
                &[]
            ),
            "Fleet run: \"lcoalhost\" is not in ~/.ssh/config (or localhost / docker:<name>) — did you mean \"localhost\"?"
        );
        assert_eq!(
            refusal("box, zebra: uptime", &["box", "localhost"], &[]),
            "Fleet run: \"zebra\" is not in ~/.ssh/config (or localhost / docker:<name>)"
        );
        assert_eq!(
            refusal(
                "web: uptime",
                &["web1", "localhost"],
                &[("web", &["web1", "wbe2"])]
            ),
            "Fleet run: \"wbe2\" in group \"web\" is not in ~/.ssh/config (or localhost / docker:<name>)"
        );
        assert_eq!(
            refusal("web, db1: uptime", &["db1", "localhost"], &[("web", &[])]),
            "Fleet run: group \"web\" has no hosts"
        );

        let mixed = ["box", "localhost", "docker:web"];
        for bad in ["uptime", "box:", ": uptime", " , : uptime"] {
            assert_eq!(
                refusal(bad, &mixed, &[]),
                "Fleet run needs 'hosts: command' — e.g. 'box: uptime', or '*: uptime' for all 1",
                "{bad:?}"
            );
        }
        assert_eq!(
            refusal("uptime", &["localhost"], &[]),
            "Fleet run needs 'hosts: command' — e.g. 'localhost: uptime'"
        );
        assert_eq!(
            refusal("uptime", &[], &[]),
            "Fleet run needs 'hosts: command'"
        );
    }

    /// Reference selection picks the successful plurality, ignores failing hosts, rejects ties, and formats summaries (#363).
    #[test]
    fn reference_output_and_summary_aggregation() {
        // Majority wins even when the odd host is listed first.
        let majority = [
            r("odd", "6.1.0", Some(0)),
            r("a", "5.15.0", Some(0)),
            r("b", "5.15.0", Some(0)),
            r("c", "5.15.0", Some(0)),
        ];
        assert_eq!(reference_output(&majority), Some("5.15.0"));
        let s = summarise(&majority, reference_output(&majority));
        assert_eq!((s.identical, s.differ, s.failed), (3, 1, 0));
        assert_eq!(s.line(), "3 identical \u{b7} 1 differ");

        // Failing hosts never vote or define the normal.
        let failed = [
            r("bad1", "Permission denied", Some(255)),
            r("bad2", "Permission denied", Some(255)),
            r("bad3", "Permission denied", None),
            r("good", "5.15.0", Some(0)),
        ];
        assert_eq!(reference_output(&failed), Some("5.15.0"));
        let s = summarise(&failed, reference_output(&failed));
        assert_eq!((s.identical, s.differ, s.failed), (1, 0, 3));
        assert_eq!(s.line(), "1 identical \u{b7} 3 failed");

        // Even split has no reference; every successful host counts as differing.
        let split = [
            r("a", "x", Some(0)),
            r("b", "x", Some(0)),
            r("c", "y", Some(0)),
            r("d", "y", Some(0)),
        ];
        assert_eq!(reference_output(&split), None);
        let s = summarise(&split, None);
        assert_eq!((s.identical, s.differ, s.failed), (0, 4, 0));
        assert_eq!(s.line(), "4 differ");

        // Empty and wholly failed runs report honestly.
        assert_eq!(reference_output(&[]), None);
        assert_eq!(summarise(&[], None).line(), "no hosts");
        let all_bad = [r("a", "boom", Some(1)), r("b", "boom", None)];
        assert_eq!(reference_output(&all_bad), None);
        assert_eq!(summarise(&all_bad, None).line(), "2 failed");
    }

    /// Differing lines report replacements, additions, and removals in order.
    #[test]
    fn differing_lines_show_both_what_is_extra_and_what_is_missing() {
        let reference = "Linux\n6.8.0-45\nx86_64\n";
        assert!(differing_lines(reference, reference).is_empty());
        assert_eq!(
            differing_lines(reference, "Linux\n6.8.0-31\nx86_64\n"),
            ["- 6.8.0-45", "+ 6.8.0-31"]
        );
        assert_eq!(
            differing_lines(reference, "Linux\n6.8.0-45\nx86_64\nextra\n"),
            ["+ extra"]
        );
        assert_eq!(differing_lines("a\nb\nc\n", "a\nc\n"), ["- b"]);
    }

    #[test]
    fn cancelled_workers_never_start_a_command_and_invalid_limits_refuse() {
        let flag = AtomicBool::new(true);
        let mut cmd = std::process::Command::new("sh");
        cmd.args(["-c", "echo should-not-run"]);
        let stopped = run_killable_with(cmd, "sh", "localhost", None, Some(&flag));
        assert_eq!(stopped.status, HostStatus::Cancelled);
        assert_eq!(stopped.output, "cancelled");
        for bad in ["", "x", "25h", "9999999999999999999h", "-2", "0.5"] {
            assert!(parse_timeout_token(bad).is_err(), "{bad}");
        }
        let request = "docker:db [1h]: echo [2m]";
        let groups = BTreeMap::new();
        let known = local_targets_in(request, &groups);
        let (hosts, command, timeout) =
            parse_request_with_timeout(request, &known, &groups).unwrap();
        assert_eq!(hosts[0], "docker:db");
        assert_eq!(command, "echo [2m]");
        assert_eq!(timeout, Some(Duration::from_secs(3600)));
    }

    #[test]
    fn per_run_timeout_syntax_and_cancellation_keep_partial_output() {
        let known: Vec<String> = ["box1", "box2", "localhost"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let empty = std::collections::BTreeMap::new();

        let (hosts, cmd, timeout) =
            parse_request_with_timeout("box1, box2 [60s]: apt-get update", &known, &empty)
                .expect("parsed");
        assert_eq!(hosts.len(), 2);
        assert_eq!(cmd, "apt-get update");
        assert_eq!(timeout, Some(Duration::from_secs(60)));

        let (_, _, mins) =
            parse_request_with_timeout("* [2m]: docker pull app", &known, &empty).expect("parsed");
        assert_eq!(mins, Some(Duration::from_secs(120)));

        let (_, _, unlimited) =
            parse_request_with_timeout("localhost [0]: echo hi", &known, &empty).expect("parsed");
        assert_eq!(unlimited, Some(Duration::ZERO));

        assert_eq!(
            parse_request_with_timeout("box1 [nope]: echo hi", &known, &empty),
            Err(RequestError::InvalidTimeout(String::from("nope")))
        );

        // Cancelling an in-flight run stops immediately and keeps partial output.
        let tmp = tempfile::tempdir().unwrap();
        let marker = tmp.path().join("printed");
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let marker_watch = marker.clone();
        std::thread::spawn(move || {
            let limit = std::time::Instant::now() + Duration::from_secs(5);
            while !marker_watch.exists() && std::time::Instant::now() < limit {
                std::thread::sleep(Duration::from_millis(10));
            }
            flag.store(true, Ordering::Relaxed);
        });
        let started = std::time::Instant::now();
        let out = run_on_hosts_stoppable(
            &[String::from("localhost")],
            &format!("echo before-cancel; touch '{}'; sleep 30", marker.display()),
            None,
            Some(cancel),
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].status, HostStatus::Cancelled);
        assert!(
            out[0].output.contains("before-cancel") && out[0].output.contains("cancelled"),
            "cancelled run must preserve partial output and note cancel: {:?}",
            out[0].output
        );

        // Remote ssh timeout note warns that the remote command may still be running.
        let note = format_stop_note(false, Some(Duration::from_secs(30)), true);
        assert!(
            note.contains("30s") && note.contains("still be running"),
            "{note}"
        );
    }

    /// `run_killable` handles background pipe holders, timeouts, spawn failures, and output exceeding a pipe buffer.
    #[test]
    fn run_killable_handles_pipes_timeouts_and_spawn_errors() {
        let mut bg = std::process::Command::new("sh");
        bg.args(["-c", "echo started; sleep 30 &"]);
        let r = run_killable(bg, "sh", "h", Duration::from_secs(20));
        assert_eq!(r.status, HostStatus::Exited(0));
        assert_eq!(r.output, "started");

        let mut slow = std::process::Command::new("sh");
        slow.args(["-c", "echo partial; exec sleep 30"]);
        let started = std::time::Instant::now();
        let r = run_killable(slow, "sh", "h", Duration::from_millis(300));
        assert_eq!(r.output, "partial\n— timed out after 300ms");
        assert_eq!(r.status, HostStatus::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));

        let missing = std::process::Command::new("/nonexistent/croft-fleet-stand-in");
        let r = run_killable(missing, "ssh", "h", Duration::from_secs(5));
        assert!(r.output.starts_with("could not run ssh: "), "{}", r.output);
        assert_eq!(r.status, HostStatus::Failed);

        let mut big = std::process::Command::new("sh");
        big.args(["-c", "head -c 300000 /dev/zero | tr '\\0' x; echo oops >&2"]);
        let r = run_killable(big, "sh", "h", Duration::from_secs(20));
        assert_eq!(
            r.status,
            HostStatus::Exited(0),
            "{}",
            &r.output[r.output.len().saturating_sub(80)..]
        );
        assert!(r.output.starts_with("xxxx"));
        assert!(r.output.ends_with("\noops"));
        assert_eq!(r.output.len(), 300_000 + "\noops".len());
    }

    /// `run_on_hosts` times localhost execution, returns ordered failure tiles in parallel for unreachable hosts, and keeps duplicate host slots independent (#363).
    #[test]
    fn run_on_hosts_collects_local_unreachable_and_duplicate_tiles() {
        let local = run_on_hosts(
            &[String::from("localhost")],
            "printf hi",
            Duration::from_secs(10),
        );
        assert_eq!(local.len(), 1);
        assert_eq!(local[0].output, "hi");
        assert_eq!(local[0].status, HostStatus::Exited(0));
        assert!(local[0].elapsed > Duration::ZERO);

        let hosts = [
            String::from("no-such-host-a.invalid"),
            String::from("no-such-host-b.invalid"),
        ];
        let started = std::time::Instant::now();
        let out = run_on_hosts(&hosts, "true", Duration::from_secs(1));
        assert_eq!(out.len(), hosts.len(), "one tile per host, always");
        assert_eq!(out[0].host, hosts[0]);
        assert_eq!(out[1].host, hosts[1]);
        for res in &out {
            assert!(!res.ok(), "an unreachable host must not read as success");
            assert!(!res.output.is_empty(), "a failed tile must say something");
        }
        assert!(
            started.elapsed() < Duration::from_secs(12),
            "hosts ran serially: {:?}",
            started.elapsed()
        );

        // Duplicate host names stay independent by request index, so neither falls back to timeout.
        // Use localhost rather than an `.invalid` ssh target so external DNS resolver latency
        // cannot trigger a genuine 1s ssh timeout on one of the duplicate tiles.
        let dup = [String::from("localhost"), String::from("localhost")];
        let out = run_on_hosts(
            &dup,
            "printf ok",
            crate::test_budget::spawn_budget(Duration::from_millis(2500)),
        );
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|res| res.host == dup[0]));
        assert!(
            out.iter()
                .all(|res| res.status == HostStatus::Exited(0) && res.output == "ok"),
            "a duplicate lost its real result: {out:?}"
        );
    }
}
