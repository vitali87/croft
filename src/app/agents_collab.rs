//! Coding agents in panes, agent and worktree lanes, approving agent edits, the AI
//! navigator, and multiplayer sessions: relay, presence and peer carets.

use super::*;

/// Names known to exist before the agent worked, by canonical directory.
pub(super) type AgentDirectories = std::sync::Arc<
    std::sync::OnceLock<
        std::collections::HashMap<PathBuf, std::collections::HashSet<std::ffi::OsString>>,
    >,
>;

/// Why the single-host lock was last refused, for announcing each reason
/// once (see `PairState::lock_denied`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum PairLockDenial {
    Busy,
    Io,
}

/// A multiplayer session's own state on this side (docs/MULTIPLAYER.md):
/// the replicated session and the relay it reaches, the merge bases kept
/// through an outage, the peers' carets and the one this croft last sent,
/// and an AI pilot's stream into a shared file.
pub(super) struct CollabState {
    /// Phase D independent-viewport collab session (docs/MULTIPLAYER.md):
    /// per-file replicated documents over the workspace's collab relay.
    /// None until the lazy connect in `poll_collab` succeeds.
    pub(super) session: Option<crate::collab::CollabSession>,
    /// The collab socket and role the launch tail exported, read once at
    /// startup. None when this croft is not a collab participant.
    pub(super) config: Option<(PathBuf, crate::collab::CollabRole)>,
    /// Throttle for the lazy relay connect (the owner starts before any
    /// guest has spawned the relay, so the first attempts fail by design).
    pub(super) last_connect: Option<std::time::Instant>,
    /// Per-file merge base harvested when the relay link died: the last
    /// replicated text every participant agreed on. A reconnect bootstrap
    /// replays only this side's offline delta against it (three-way with the
    /// owner's snapshot), so owner edits made during the outage survive.
    pub(super) offline_base: std::collections::HashMap<String, String>,
    /// Peers' last-known carets by site id. Painted as ghost carets in the
    /// peer's color when their file is active, with a name tag while the
    /// caret is inside its fade window.
    pub(super) carets: std::collections::HashMap<u64, CollabCaret>,
    /// The last caret this croft broadcast, so an unmoved cursor sends
    /// nothing on the tick.
    pub(super) caret_sent: Option<(String, usize, usize)>,
    /// Whether any caret name tag was inside its fade window last tick;
    /// flipping to false is the one redraw an expiring tag needs.
    pub(super) labels_visible: bool,
    /// Some while an AI pilot (`croft pair`) streams an edit into a shared
    /// file: drives the status badge and the gutter stop button; cleared by
    /// the pilot's StreamState(inactive) broadcast.
    pub(super) stream: Option<CollabStreamInfo>,
}

impl CollabState {
    /// Not connected; `config` is the socket and role the launch exported,
    /// if this croft is a participant.
    pub(super) fn new() -> Self {
        Self {
            config: crate::collab::CollabChannel::env_config(),
            ..Self::detached()
        }
    }

    /// No session, socket, merge base, caret or stream.
    fn detached() -> Self {
        Self {
            session: None,
            config: None,
            last_connect: None,
            offline_base: std::collections::HashMap::new(),
            carets: std::collections::HashMap::new(),
            caret_sent: None,
            labels_visible: false,
            stream: None,
        }
    }

    /// Start this side over for a workspace switch. A session this window
    /// started as the navigator's host (`session_ends`: the switch released
    /// the old root's host lock) ends with that lock, with its socket and
    /// any AI stream it carried; the stream comes back so the switch can
    /// close its undo step, as the pilot's "stream ended" would have
    /// (#2891). A session croft was launched into stays connected, with
    /// its stream. Either way the old root's merge bases and the peers'
    /// carets go: both are keyed by root-relative file, so a same-named
    /// file under the new root must neither merge with nor wear them; a
    /// live session repopulates its carets on the next poll. The connect
    /// throttle, the last caret sent and whether a name tag shows carry
    /// over.
    pub(super) fn rebind(&mut self, session_ends: bool) -> Option<CollabStreamInfo> {
        let Self {
            session,
            config,
            last_connect,
            offline_base: _,
            carets: _,
            caret_sent,
            labels_visible,
            stream,
        } = std::mem::replace(self, Self::detached());
        let (session, config, stream, ended) = if session_ends {
            drop(session);
            (None, None, None, stream)
        } else {
            (session, config, stream, None)
        };
        *self = Self {
            session,
            config,
            last_connect,
            caret_sent,
            labels_visible,
            stream,
            ..Self::detached()
        };
        ended
    }
}

/// A pair record's seat-defining fields: provider, server address, model and
/// context window.
pub(super) type SeatKey = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<usize>,
);

pub(super) fn seat_key(r: &crate::session::PairRecord) -> SeatKey {
    (
        r.provider.clone(),
        r.base_url.clone(),
        r.model.clone(),
        r.context,
    )
}

/// The AI navigator's own state (docs/MULTIPLAYER.md): its seat and the
/// workspace's pair record, the single-host lock, the turn being streamed
/// and the notes it left, and the proactive looks.
pub(super) struct PairState {
    /// The resident navigator (docs/MULTIPLAYER.md): the in-process pilot
    /// host, seated while the workspace's pair record is enabled. Dropping
    /// it tears the seat down (revert, hang up, grace-kill).
    pub(super) host: Option<crate::pair_host::PairHost>,
    /// What the seated host was built from (provider, server, model, window):
    /// a record rewritten by ANOTHER window, or by `croft pair --context`,
    /// changes it, and the window that hosts the navigator then replaces its
    /// host.
    pub(super) seated_for: Option<SeatKey>,
    /// The record and endpoint that supplied the pending or displayed choices.
    pub(super) models_source: Option<(PathBuf, SeatKey)>,
    pub(super) model_endpoints: Vec<(String, String)>,
    /// The model list a "Navigator: Choose Model" fetch is bringing back (the
    /// request runs off the UI thread; the tick opens the picker).
    pub(super) models_rx: Option<std::sync::mpsc::Receiver<Vec<ServerModels>>>,
    /// Where the workspace's pair activation record lives. A field so tests
    /// point it at a tempdir instead of the real sessions dir.
    pub(super) record_path: PathBuf,
    /// The collab socket the navigator (and a self-appointed owner seat)
    /// uses. A field for the same test reason.
    pub(super) socket: PathBuf,
    /// Path of the single-host lock (see [`Self::host_lock`]). A field for the
    /// same test reason.
    pub(super) host_lock_path: PathBuf,
    /// Cadence gate for the pair-record stat (1s, not every tick).
    pub(super) last_check: Option<std::time::Instant>,
    /// Per-file (0-based row, body) snapshots of the navigator's anchored
    /// notes, refreshed each tick from the host; drives the gutter ◆ marks
    /// and the note popup.
    pub(super) navigator_notes: std::collections::HashMap<String, Vec<(u64, usize, String)>>,
    /// The navigator's prose accumulated over the streaming turn; lands as
    /// one comment box at the turn's origin when the turn ends (boxes are
    /// the navigator's single voice — there is no OUTPUT channel for it).
    pub(super) commentary_buf: String,
    pub(super) visuals: super::web_preview::Visualizations,
    /// The reasoning of the navigator's last turn (replaced each turn).
    pub(super) thinking: String,
    /// Where the current turn was invoked: (collab file key, 0-based row).
    /// Anchors the turn's commentary box.
    pub(super) turn_origin: Option<(String, usize)>,
    /// The comment box a reply turn answers: the navigator's prose is
    /// appended to it (one thread) rather than opening a second box.
    pub(super) reply_note: Option<u64>,
    /// Notes the navigator left since its turn started, so the TurnDone
    /// status can surface them instead of overwriting the NoteAdded status.
    pub(super) notes_this_turn: usize,
    /// The file the turn's notes LAST landed in (anchors the turn's prose
    /// when the invocation origin is unknown).
    pub(super) last_noted_file: Option<String>,
    /// Every file the turn's notes landed in: the TurnDone hint names the
    /// file only when there is exactly one ("3 comments in b.rs" was a lie
    /// when two of them sat in a.rs).
    pub(super) noted_files: std::collections::BTreeSet<String>,
    /// Held while this croft is the self-appointed navigator owner: exactly
    /// one plain croft per workspace may host the pilot (and claim collab
    /// owner site 1). Released by the OS on exit, so a crashed host hands off.
    pub(super) host_lock: Option<crate::session::PairHostLock>,
    /// Set when the pilot died or failed to seat: suppresses the 1s re-seat
    /// so a broken claude (unauthenticated, missing, crashing) is not
    /// respawned forever. Cleared when the record is deactivated OR
    /// rewritten (any `croft pair` run re-arms seating, as the CLI
    /// promises), so an explicit off/on (or toggle) re-activates. Matches
    /// the LSP precedent: no auto-respawn within a session; a fresh croft
    /// retries.
    pub(super) navigator_down: bool,
    /// The pair record's raw bytes at the last 1s check: changed bytes mean
    /// someone ran `croft pair` (even enabled→enabled — every write stamps
    /// the record, so no rewrite is byte-identical) and clear
    /// [`Self::navigator_down`]. Content, not mtime: a same-grain rewrite on a
    /// coarse-timestamp filesystem keeps its mtime.
    pub(super) last_record_raw: Option<Vec<u8>>,
    /// The record's bytes changed since inline suggestions last resolved
    /// their model, so they resolve it again (#1045 review). Set from the
    /// start, so a workspace's first check resolves against its own record.
    pub(super) inline_recheck: bool,
    /// Which host-lock refusal has already been announced: the losing
    /// window keeps polling for takeover every second, and re-announcing
    /// each poll clobbered its status line forever (and forced a 1 Hz
    /// repaint). The KIND is latched, not just the fact, so a refusal that
    /// changes reason (an fd limit clears and another window now holds the
    /// lock, or the reverse) is announced again rather than leaving a
    /// message that is no longer true (#337). Per kind, not per message: an
    /// open failure whose errno changes keeps the first announcement.
    pub(super) lock_denied: Option<PairLockDenial>,
    /// Proactive navigator looks (docs/MULTIPLAYER.md): a completed new
    /// construct plus a typing pause hands the seated navigator a
    /// comment-only turn on its own. Opt-out via
    /// `Prefs::disable_proactive_navigator` / the palette toggle.
    pub(super) proactive_navigator_enabled: bool,
    /// Per file, the edit_seq the proactive trigger last scanned: one
    /// buffer state is parsed at most once, however long the pause lasts
    /// and however often the driver switches tabs across visited files.
    pub(super) proactive_scanned: std::collections::HashMap<PathBuf, u64>,
    /// Test seam: builds the PairHost from the config (the real path spawns
    /// the claude CLI, which a test must never do).
    #[cfg(test)]
    #[allow(clippy::type_complexity)]
    pub(super) spawn_override:
        Option<Box<dyn Fn(&crate::pair::PairConfig) -> anyhow::Result<crate::pair_host::PairHost>>>,
}

impl PairState {
    /// Not seated, for the workspace at `root`; `proactive_navigator_enabled`
    /// is the setting read at start.
    pub(super) fn new(root: &Path, proactive_navigator_enabled: bool) -> Self {
        Self {
            host: None,
            seated_for: None,
            models_rx: None,
            models_source: None,
            model_endpoints: Vec::new(),
            record_path: crate::session::pair_record_path(root),
            socket: crate::session::collab_socket_path(root),
            host_lock_path: crate::session::pair_host_lock_path(root),
            last_check: None,
            navigator_notes: std::collections::HashMap::new(),
            commentary_buf: String::new(),
            visuals: Default::default(),
            thinking: String::new(),
            turn_origin: None,
            reply_note: None,
            notes_this_turn: 0,
            last_noted_file: None,
            noted_files: std::collections::BTreeSet::new(),
            host_lock: None,
            navigator_down: false,
            last_record_raw: None,
            inline_recheck: true,
            lock_denied: None,
            proactive_navigator_enabled,
            proactive_scanned: std::collections::HashMap::new(),
            #[cfg(test)]
            spawn_override: None,
        }
    }

    /// Start over for the workspace at `root` (#2062): everything here
    /// belongs to one workspace and is built afresh by [`Self::new`], so a
    /// field added later is reset by a switch without anyone listing it.
    /// Kept: the proactive-looks setting, which is not the workspace's;
    /// which buffer states the proactive look has already scanned, which is
    /// keyed by the file's full path and edit count, as before the switch;
    /// and the test seam.
    ///
    /// Returns the old workspace's seat and host lock: their teardown
    /// reaches outside the group (the seat's carets, the collab session the
    /// lock appointed), so the caller does it.
    pub(super) fn rebind(
        &mut self,
        root: &Path,
    ) -> (
        Option<crate::pair_host::PairHost>,
        Option<crate::session::PairHostLock>,
    ) {
        let fresh = Self {
            proactive_scanned: std::mem::take(&mut self.proactive_scanned),
            #[cfg(test)]
            spawn_override: self.spawn_override.take(),
            ..Self::new(root, self.proactive_navigator_enabled)
        };
        let old = std::mem::replace(self, fresh);
        (old.host, old.host_lock)
    }
}

/// Canonicalise `path` even when it no longer exists.
///
/// `std::fs::canonicalize` stats the final component, so it fails on a path
/// that has been deleted — and a deletion event carries exactly such a path.
/// Resolving the deepest ancestor that still exists and re-attaching the tail
/// gives the same answer for a live path and a usable one for a dead path,
/// which is what lets a removal clear the row it created (#345).
///
/// `None` when nothing on the way to the filesystem root resolves, and also
/// for a path with no file name to strip — a bare root, or one ending in
/// `..` — which cannot be climbed any further.
pub(super) fn canonicalize_existing_ancestor(path: &Path) -> Option<PathBuf> {
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    let mut probe = path.to_path_buf();
    loop {
        if let Ok(canon) = std::fs::canonicalize(&probe) {
            let mut out = canon;
            for part in tail.iter().rev() {
                out.push(part);
            }
            return Some(out);
        }
        // `file_name` is None for a root or `..`; either way there is
        // nothing further to climb.
        tail.push(probe.file_name()?.to_os_string());
        probe = probe.parent()?.to_path_buf();
    }
}

/// What an Agent Lane row's `+n −m` was counted from (#345, #1051): its
/// baseline (the reviewed snapshot or the implicit pre-agent one), the
/// agent's last write, the encoding both sides decode with, and the file's
/// mtime on disk.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct LaneCountKey {
    pub reviewed_millis: Option<u64>,
    pub reviewed_hash: Option<u64>,
    pub pre_agent: crate::agent_lane::PreAgentBaseline,
    pub current_hash: u64,
    pub encoding: Option<&'static encoding_rs::Encoding>,
    pub mtime: Option<std::time::SystemTime>,
}

/// Cached `(count_key, line_counts)` stored per `(agent, path)` in
/// `App::lane_change_counts` (#345, #1051).
pub(super) type LaneChangeEntry = (LaneCountKey, Option<(usize, usize)>);

/// Limit expensive diffs to one at a time. The key invalidates stale results.
pub(super) struct LaneCountJob {
    pub row: (String, PathBuf),
    pub key: LaneCountKey,
    pub job: crate::jobs::Job<Option<(usize, usize)>>,
}

/// Both sides of an agent-lane row's diff and `+n −m` (#345, #1051), decoded
/// the way the file's tab decodes it.
pub(super) struct AgentLaneTexts {
    /// The baseline: what the user reviewed, or what the file held before
    /// the agent first wrote it.
    pub before: String,
    /// The file on DISK, which is where the agent's writes are. An open
    /// tab's unsaved text is the user's, not the agent's, and the count and
    /// the diff must show the same thing.
    pub after: String,
    /// Anchored to a review (`(reviewed)`), not the implicit baseline
    /// (`(before <agent>)`).
    pub reviewed: bool,
    /// The Local History snapshot `before` came from, `(millis, raw bytes)`,
    /// when Restore Snapshot may write it back.
    pub restore: Option<(u64, Vec<u8>)>,
    pub encoding: &'static encoding_rs::Encoding,
}

/// One agent's first write to a file, whose implicit baseline is decided off
/// the UI thread (#1051): reading Local History and the git index means file
/// reads and a git process, which the frame loop never waits on.
pub(super) struct PreAgentRead {
    pub path: PathBuf,
    /// Names the row's `Pending` baseline, so a late result never lands on a
    /// row that was dropped and recreated since.
    pub token: u64,
    /// The hash the write was recorded at: a source that already holds it
    /// is from after the write, not before.
    pub written_hash: u64,
    /// Another lane's last recorded write to the file, if one tracks it:
    /// then the file held exactly that before this write, and a source that
    /// holds anything else is out of date.
    pub before_hash: Option<u64>,
    pub prior_millis: Option<u64>,
    /// An open tab's last-saved text, kept by the sweep just before the
    /// reload that brought this write in.
    pub buffer: Option<Vec<u8>>,
    /// The watcher reported the file created.
    pub created: bool,
    /// When the write was attributed: Local History newer than this is not
    /// from before it.
    pub cutoff: std::time::SystemTime,
}

/// A batch of [`PreAgentRead`]s on a job, with the `(path, token)` of each so
/// a job that dies can still settle its rows.
pub(super) type PreAgentJob = (
    String,
    Vec<(PathBuf, u64)>,
    crate::jobs::Job<Vec<(PathBuf, u64, crate::agent_lane::PreAgentBaseline)>>,
);

/// The key an open tab's pre-agent text is kept under until its write is
/// attributed (#1051): the resolved path, since the sweep reads a tab's path
/// and the drain the watcher's, which can spell one file two ways.
pub(super) fn pre_agent_key(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Where the implicit baselines croft captures itself are kept (#1051): an
/// open tab's text from before an agent's reload, a git blob. Apart from
/// Local History, so the TIMELINE never lists them as the user's saves and
/// never offers a re-encoded tab's text as a version to restore.
pub(super) fn agent_baseline_store(history_root: &Path) -> PathBuf {
    history_root.join("agent-baselines")
}

/// Decide one first write's implicit baseline (#1051), in the issue's order:
/// the open tab's text from just before the reload, else the newest Local
/// History snapshot from before the write, else the git index (a version the
/// user staged before the agent ran) then `HEAD`, else empty for a file the
/// agent created. Every candidate but the tab's text must not already hold
/// the agent's write, and must match another lane's last write when one
/// recorded it. Whatever cannot be vouched for is `Unavailable`, never an
/// empty file or a guess.
pub(super) fn read_pre_agent_baseline(
    history_root: &Path,
    store: &Path,
    read: &PreAgentRead,
) -> crate::agent_lane::PreAgentBaseline {
    use crate::agent_lane::{MAX_HASH_BYTES, PreAgentBaseline, content_hash};
    // Too large to hash is too large to diff: the write was recorded at a
    // size-and-mtime stamp, so no candidate can be checked against it.
    if std::fs::metadata(&read.path).map_or(true, |m| m.len() > MAX_HASH_BYTES) {
        return PreAgentBaseline::Unavailable;
    }
    let fits = |bytes: &[u8]| {
        let hash = content_hash(bytes);
        bytes.len() as u64 <= MAX_HASH_BYTES
            && hash != read.written_hash
            && read.before_hash.is_none_or(|want| hash == want)
    };
    let capture = |bytes: &[u8]| {
        App::record_agent_copy(store, &read.path, bytes)
            .map_or(PreAgentBaseline::Unavailable, |millis| {
                PreAgentBaseline::Captured { millis }
            })
    };
    // The observer captured the editor's saved text before this agent's
    // working interval. A user save can supersede another lane's last hash.
    if let Some(bytes) = read
        .buffer
        .as_deref()
        .filter(|b| content_hash(b) != read.written_hash)
    {
        return capture(bytes);
    }
    let cutoff = read
        .cutoff
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let candidates = crate::history::candidates_in(history_root, &read.path);
    let known = |file: &Path| {
        read.before_hash
            .is_some_and(|want| std::fs::read(file).is_ok_and(|bytes| content_hash(&bytes) == want))
    };
    for (i, snap) in candidates.iter().enumerate() {
        let timely = u128::from(snap.millis) < cutoff.as_millis();
        if !timely && read.before_hash.is_none() {
            continue;
        }
        let Ok(bytes) = std::fs::read(&snap.file) else {
            continue;
        };
        let hash = content_hash(&bytes);
        // Of two from one time (a link's own store and its target's), the one
        // known to be what the agent wrote over.
        if read.before_hash.is_some_and(|want| want != hash)
            && candidates[i + 1..]
                .iter()
                .take_while(|s| s.millis == snap.millis)
                .any(|s| known(&s.file))
        {
            continue;
        }
        // A second edit can share a millisecond with the review of the
        // first. An exact hash match independently verifies it.
        let saved_after_prior = read.prior_millis.is_none_or(|t| t > 0 && snap.millis > t);
        if bytes.len() as u64 <= MAX_HASH_BYTES
            && hash != read.written_hash
            && (read.before_hash == Some(hash) || (timely && saved_after_prior))
        {
            // A normal save can replace this timeline entry. Archive the
            // exact bytes just checked before handing the row its anchor.
            return App::record_agent_copy(store, &read.path, &bytes).map_or(
                PreAgentBaseline::Unavailable,
                |copy_millis| PreAgentBaseline::HistoryCopy {
                    millis: snap.millis,
                    copy_millis,
                },
            );
        }
    }
    // The repository that owns the FILE, asked from its own folder: a
    // nested repository or submodule is not in the workspace's index.
    let repo = read
        .path
        .parent()
        .and_then(crate::git::repo_toplevel)
        .and_then(|repo| Some((super::scm::relative_to_repo(&read.path, &repo)?, repo)));
    if let Some((rel, repo)) = repo {
        // A later staging operation can replace the user's staged version
        // before the worker runs. Never substitute HEAD for a rejected blob.
        let Some(index) = crate::git::index_path(&repo) else {
            return PreAgentBaseline::Unavailable;
        };
        let stamp = || {
            let m = std::fs::metadata(&index).ok()?;
            Some((m.modified().ok()?, m.len(), m.created().ok()))
        };
        let before = stamp();
        let staged = crate::git::read_bytes_at_index(&repo, &rel);
        match staged {
            Ok(Some(bytes))
                if before.is_some_and(|(modified, _, _)| {
                    modified < read.cutoff
                        || crate::git::index_entry_predates(&repo, &rel, read.cutoff)
                }) && before == stamp()
                    && fits(&bytes) =>
            {
                return capture(&bytes);
            }
            Ok(None)
                if read.created
                    && read.before_hash.is_none()
                    && crate::git::absent_at_head(&repo, &rel) =>
            {
                return PreAgentBaseline::Empty;
            }
            _ => return PreAgentBaseline::Unavailable,
        }
    }
    // Created, and no lane saw the file before: nothing was there.
    if read.created && read.before_hash.is_none() {
        return PreAgentBaseline::Empty;
    }
    PreAgentBaseline::Unavailable
}

impl App {
    /// Keep the language server's check in step with the proposal at the
    /// head of the queue (#347): send a new head's text as its file's
    /// content, and when a proposal leaves the head, give the file back:
    /// an open buffer's text is resent, a file no tab has is closed.
    pub fn sync_approval_check(&mut self) {
        let head = self
            .approvals
            .front()
            .map(|p| (p.arrived, p.proposal.path.clone(), p.proposal.after.clone()));
        if let Some(check) = self.approval_check.as_ref()
            && head.as_ref().map(|(arrived, ..)| *arrived) != Some(check.arrived)
        {
            self.end_approval_check();
        }
        let Some((arrived, path, after)) = head else {
            return;
        };
        if self.approval_check.is_some() {
            return;
        }
        let Some(lsp) = self.lsp.manager.as_ref() else {
            return;
        };
        // An open file is checked under the mode picked for it, and not at
        // all under one with no server, Plain Text (#1066).
        let picked = self
            .editor_layout
            .all_groups(&self.editor)
            .flat_map(|group| group.editors.iter())
            .find(|tab| {
                tab.path.as_deref() == Some(path.as_path())
                    && tab.language_picked_by_hand()
                    && !tab.has_non_text_view()
            })
            .map(tab_lsp_language);
        let language = picked.unwrap_or_else(|| crate::lsp::Language::from_path(&path));
        if language.is_none() {
            return;
        }
        let opened = !self.lsp.last_seen.contains_key(&path);
        if opened {
            lsp.open_doc_with_language(path.clone(), after, picked.flatten(), None);
        } else {
            lsp.change_doc(path.clone(), after);
        }
        self.approval_check = Some(crate::agent_approval::ProposalCheck {
            arrived,
            started: std::time::Instant::now(),
            path,
            opened,
            by_server: std::collections::HashMap::new(),
        });
    }

    pub(super) fn end_approval_check(&mut self) {
        let Some(check) = self.approval_check.take() else {
            return;
        };
        // `sync_lsp` keeps a file open for a tab in any split group (#915).
        let tab_has_it = self.open_buffer_paths().contains(&check.path);
        if tab_has_it && (!check.opened || !self.lsp.last_seen.contains_key(&check.path)) {
            // A seq no tab has makes `sync_lsp` send the buffer's text next
            // tick, over the proposal's. (A tab opened during a check of a
            // file the check had opened needs the same: the server has it
            // open already, with the proposal.)
            self.lsp.last_seen_tab.remove(&check.path);
            self.lsp.last_seen.insert(check.path, u64::MAX);
        } else if check.opened {
            if let Some(lsp) = self.lsp.manager.as_ref() {
                lsp.close_doc(check.path.clone());
            }
            self.lsp.last_seen.remove(&check.path);
            self.lsp.last_seen_tab.remove(&check.path);
        }
    }

    /// Take agent edit proposals off the hook socket and drop the ones
    /// whose hook has already given up, keeping the popup on the head of
    /// the queue.
    pub(super) fn drain_hook_requests(&mut self) -> bool {
        let head = self.approvals.front().map(|p| p.arrived);
        let mut changed = match self.hook_listener.as_ref() {
            Some(listener) => crate::agent_approval::accept_into(listener, &mut self.approvals),
            None => false,
        };
        // Auto-approved edits are answered before anyone is notified.
        changed |= self.apply_auto_approve();
        self.notify_new_approvals();
        let now = std::time::Instant::now();
        let before = self.approvals.len();
        self.approvals.retain(|p| !p.expired(now));
        changed |= self.approvals.len() != before;
        if self.approvals.front().map(|p| p.arrived) != head {
            self.approval_ui = None;
        }
        changed |= self.check_approval_edit();
        if self.approvals.is_empty() {
            self.approval_ui = None;
        } else if self.approval_ui.is_none() && self.approval_edit.is_none() {
            self.approval_ui = Some(crate::agent_approval::ApprovalUi::new(now));
            changed = true;
        }
        self.refresh_approval_target_dirty();
        changed
    }

    /// The unsaved text of `path`'s tab, if croft has it open and dirty in
    /// any editor group. An agent's proposal is computed from disk, so it
    /// knows nothing of these edits (#347).
    pub(super) fn dirty_tab_lines(&self, path: &Path) -> Option<Vec<String>> {
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        let want = canon(path);
        let groups = self.editor_layout.all_groups(&self.editor);
        groups
            .flat_map(|g| g.editors.iter())
            .find(|e| e.dirty && e.path.as_deref().is_some_and(|p| canon(p) == want))
            .map(|e| e.lines.clone())
    }

    /// Keep the popup's dirty-target flag current: the tab may be saved or
    /// edited while the proposal waits.
    pub(super) fn refresh_approval_target_dirty(&mut self) {
        let dirty = self
            .approvals
            .front()
            .is_some_and(|p| self.dirty_tab_lines(&p.proposal.path).is_some());
        if let Some(ui) = self.approval_ui.as_mut() {
            ui.target_dirty = dirty;
        }
    }

    /// Tell the notification sinks about each proposal that arrived since
    /// the last pass, once, with its Approve and Deny links (#359).
    pub(super) fn notify_new_approvals(&mut self) {
        for i in 0..self.approvals.len() {
            if self.approvals[i].notified {
                continue;
            }
            self.approvals[i].notified = true;
            let pending = &self.approvals[i];
            let path = &pending.proposal.path;
            let file = path
                .strip_prefix(&self.hook_root)
                .unwrap_or(path)
                .display()
                .to_string();
            let event = crate::notifications::Event::ApprovalPending {
                agent: pending.request.agent.clone(),
                file,
                token: pending.token.clone(),
            };
            self.notifier
                .emit(event, &self.hook_root, &remote_host_label());
        }
    }

    /// Answer "allow" to every queued proposal from the auto-approved agent
    /// while its window lasts (#347), and drop the window once it ends.
    /// Returns true when anything was approved or the window closed.
    pub(super) fn apply_auto_approve(&mut self) -> bool {
        let Some((agent, until)) = self.auto_approve.clone() else {
            return false;
        };
        let now = std::time::Instant::now();
        if now >= until {
            self.auto_approve = None;
            self.status = format!("Stopped auto-approving {agent}: its 10 minutes are up");
            return true;
        }
        let mut approved = Vec::new();
        let mut kept = std::collections::VecDeque::new();
        // A file with unsaved edits in croft is never approved unseen: the
        // agent's edit would land under them. It waits for the popup, which
        // offers the merge (#347).
        let dirty: Vec<bool> = self
            .approvals
            .iter()
            .map(|p| self.dirty_tab_lines(&p.proposal.path).is_some())
            .collect();
        for (p, dirty) in std::mem::take(&mut self.approvals).into_iter().zip(dirty) {
            if p.request.agent == agent && !dirty {
                approved.push(p.proposal.path.display().to_string());
                p.answer(&crate::agent_hook::Decision::Allow);
            } else {
                kept.push_back(p);
            }
        }
        self.approvals = kept;
        if approved.is_empty() {
            return false;
        }
        if self.approvals.is_empty() {
            self.approval_ui = None;
        }
        self.status = format!("Auto-approved {agent}'s edit to {}", approved.join(", "));
        true
    }

    /// Agents: Stop Auto-Approving (#347).
    pub(super) fn stop_auto_approve(&mut self) {
        self.status = match self.auto_approve.take() {
            Some((agent, _)) => format!("Stopped auto-approving {agent}"),
            None => String::from("No agent is being auto-approved"),
        };
    }

    pub(super) fn handle_approval_key(&mut self, key: KeyEvent) {
        let rows = self
            .approvals
            .front()
            .map(|p| crate::agent_approval::diff_rows(&p.proposal).len())
            .unwrap_or(0);
        let Some(ui) = self.approval_ui.as_mut() else {
            return;
        };
        let Some(decision) = ui.key(key, std::time::Instant::now(), rows) else {
            if std::mem::take(&mut ui.edit_requested) {
                self.start_approval_edit();
            }
            return;
        };
        // Approving over unsaved edits would have the agent's write land
        // under them: merge instead, and approve what the merge saves.
        if matches!(decision, crate::agent_hook::Decision::Allow) && ui.target_dirty {
            ui.approve_all = false;
            self.start_approval_edit();
            return;
        }
        let approve_all = ui.approve_all;
        if let Some(head) = self.approvals.pop_front() {
            if approve_all {
                let agent = head.request.agent.clone();
                self.auto_approve = Some((
                    agent.clone(),
                    std::time::Instant::now() + crate::agent_approval::AUTO_APPROVE_FOR,
                ));
                self.status = format!(
                    "Approving every edit from {agent} for 10 minutes (Agents: Stop Auto-Approving ends it)"
                );
            }
            head.answer(&decision);
        }
        // What was already queued from that agent goes through too.
        if approve_all {
            self.apply_auto_approve();
        }
        self.approval_ui = (!self.approvals.is_empty())
            .then(|| crate::agent_approval::ApprovalUi::new(std::time::Instant::now()));
    }

    /// `e` in the approval popup (#347): open the head proposal's text as a
    /// scratch file named like the real one (so it gets its language's
    /// highlighting and server), with the popup put away. Saving it
    /// approves the saved text; closing it unsaved brings the popup back.
    pub(super) fn start_approval_edit(&mut self) {
        let Some(head) = self.approvals.front() else {
            return;
        };
        // Refused up front rather than after the user has done the editing.
        if let Err(why) = crate::agent_approval::edited_input(
            &head.request.tool,
            &head.request.input,
            head.proposal.before.as_deref(),
            &head.proposal.after,
        ) {
            self.status = why;
            return;
        }
        let name = head
            .proposal
            .path
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_else(|| std::ffi::OsString::from("proposal.txt"));
        let dir = croft_cache_dir().join("approval-edits").join(&head.token);
        let file = dir.join(name);
        let token = head.token.clone();
        let agent = head.request.agent.clone();
        let written = std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(&file, &head.proposal.after));
        if let Err(e) = written {
            self.status = format!("Could not open the proposal to edit: {e}");
            return;
        }
        let target = head.proposal.path.clone();
        let base: Vec<String> = head
            .proposal
            .before
            .as_deref()
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect();
        let theirs: Vec<String> = head.proposal.after.lines().map(str::to_string).collect();
        let yours = self.dirty_tab_lines(&target);
        // A tab of its own: `open` on the strip's deref would load the
        // scratch file INTO the current tab, over whatever it held.
        if let Err(e) = self.editor.open_pinned(&file) {
            self.status = format!("Could not open the proposal to edit: {e}");
            return;
        }
        self.approval_ui = None;
        self.approval_edit = Some((token, file));
        self.approval_merge_into = None;
        self.focus_pane(Pane::Editor);
        let Some(yours) = yours else {
            self.status = format!(
                "Editing {agent}'s proposal: save to approve it as edited, close the tab unsaved to go back"
            );
            return;
        };
        // Three-way: the disk text both started from, your unsaved edits
        // as Current, the agent's proposal as Incoming. What is saved is
        // what the agent writes, and your tab takes it too.
        let (mut mv, result) = crate::merge_editor::MergeView::new(base, yours, theirs, false);
        let end = self.editor.lines.len();
        self.editor.splice_result_rows(0, end, result);
        mv.synced_len = self.editor.lines.len();
        mv.synced_seq = self.editor.edit_seq;
        mv.anchor_panes_on(0);
        let n = mv.conflicts.len();
        if let Some(row) = mv.conflicts.first().map(|c| c.result_start) {
            self.editor.cursor_row = row.min(self.editor.lines.len().saturating_sub(1));
            self.editor.cursor_col = 0;
        }
        mv.proposal_from = Some(agent.clone());
        self.editor.merge = Some(mv);
        self.approval_merge_into = Some(target);
        self.status = format!(
            "Merging {agent}'s proposal with your unsaved edits ({n} conflict{}): save to approve the result, close the tab unsaved to go back",
            if n == 1 { "" } else { "s" }
        );
    }

    /// Keep an in-progress proposal edit honest (#347): the proposal gone
    /// (answered elsewhere, or the agent stopped waiting) ends it with a
    /// note; its tab closed unsaved ends it quietly, and the popup returns.
    pub(super) fn check_approval_edit(&mut self) -> bool {
        let Some((token, file)) = self.approval_edit.clone() else {
            return false;
        };
        if !self.approvals.iter().any(|p| p.token == token) {
            self.approval_edit = None;
            self.status = String::from(
                "The agent stopped waiting for that edit, so saving it approves nothing",
            );
            return true;
        }
        let groups = self.editor_layout.all_groups(&self.editor);
        let open = groups
            .flat_map(|g| g.editors.iter())
            .any(|e| e.path.as_deref() == Some(file.as_path()));
        if !open {
            self.approval_edit = None;
            let _ = std::fs::remove_file(&file);
            return true;
        }
        false
    }

    /// A save of the proposal being edited approves it with the saved text
    /// as the tool's new input (#347), and closes the scratch tab.
    pub(super) fn approve_saved_edit(&mut self, saved: &std::path::Path) {
        let Some((token, file)) = self.approval_edit.clone() else {
            return;
        };
        if saved != file {
            return;
        }
        let Some(idx) = self.approvals.iter().position(|p| p.token == token) else {
            self.approval_edit = None;
            self.status = String::from(
                "The agent stopped waiting for that edit, so saving it approves nothing",
            );
            return;
        };
        let unresolved = self
            .editor
            .merge
            .as_ref()
            .filter(|_| self.editor.path.as_deref() == Some(file.as_path()))
            .map_or(0, |mv| mv.unresolved_count());
        if unresolved > 0 {
            self.status = format!(
                "{unresolved} conflict{} left: resolve {} and save again; nothing approved yet",
                if unresolved == 1 { "" } else { "s" },
                if unresolved == 1 { "it" } else { "them" }
            );
            return;
        }
        let text = match std::fs::read_to_string(&file) {
            Ok(t) => t,
            Err(e) => {
                self.status = format!("Could not read the edited proposal: {e}");
                return;
            }
        };
        let pending = &self.approvals[idx];
        let input = match crate::agent_approval::edited_input(
            &pending.request.tool,
            &pending.request.input,
            pending.proposal.before.as_deref(),
            &text,
        ) {
            Ok(input) => input,
            Err(why) => {
                self.status = why;
                return;
            }
        };
        let Some(pending) = self.approvals.remove(idx) else {
            return;
        };
        let agent = pending.request.agent.clone();
        pending.answer(&crate::agent_hook::Decision::AllowEdited { input });
        self.approval_edit = None;
        if self.editor.path.as_deref() == Some(file.as_path()) {
            self.editor.close_active();
        }
        let _ = std::fs::remove_file(&file);
        self.status = format!("Approved {agent}'s edit as you changed it");
        if let Some(target) = self.approval_merge_into.take() {
            // Your tab takes the merged text, one Undo from your edits, so
            // the agent's write lands on what the buffer already holds.
            let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            let want = canon(&target);
            let lines: Vec<String> = text.lines().map(str::to_string).collect();
            let groups = self
                .editor_layout
                .inactive_groups_mut()
                .chain(std::iter::once(&mut self.editor));
            for tab in groups
                .flat_map(|g| g.editors.iter_mut())
                .filter(|e| e.path.as_deref().is_some_and(|p| canon(p) == want))
            {
                let end = tab.lines.len();
                tab.splice_result_rows(0, end, lines.clone());
            }
            self.status = format!(
                "Approved the merge of your edits and {agent}'s; your tab holds the same text"
            );
        }
        if !self.approvals.is_empty() {
            self.approval_ui = Some(crate::agent_approval::ApprovalUi::new(
                std::time::Instant::now(),
            ));
        }
    }

    pub(super) fn render_approval_popup(&self, frame: &mut ratatui::Frame) {
        let (Some(ui), Some(head)) = (self.approval_ui.as_ref(), self.approvals.front()) else {
            return;
        };
        let area = frame.area();
        crate::widgets::approval_popup::render(
            area,
            frame.buffer_mut(),
            self.theme,
            head,
            ui,
            self.approvals.len(),
            self.workspace_root(),
            self.approval_check
                .as_ref()
                .filter(|c| c.arrived == head.arrived),
        );
    }

    /// "Session: Participants" (Cmd+K A): who is attached to this
    /// multiplayer session, from the host's presence sidecar
    /// (docs/MULTIPLAYER.md). Enter on a row opens the action picker.
    pub(super) fn open_participants_picker(&mut self) {
        if self.session_channel.is_none() {
            self.status = String::from("Not a persistent session (start one with `croft attach`)");
            return;
        }
        let rows: Vec<crate::widgets::list_picker::ListRow> = self
            .session_participants
            .iter()
            .map(participant_row)
            .collect();
        let picker = crate::widgets::list_picker::ListPicker::new(
            crate::widgets::list_picker::ListPurpose::SessionParticipant,
            "Session Participants",
            rows,
        );
        self.open_list_picker(picker, "No participants yet");
    }

    /// Session: Detach (#679): disconnect the client that asked, when only
    /// one client can have (see `sole_detach_target`). The session keeps
    /// running, and the client restores its terminal on the way out.
    pub(super) fn detach_session_client(&mut self) {
        if self.session_channel.is_none() {
            self.status =
                String::from("Not attached to a persistent session: nothing to detach from");
            return;
        }
        // Only a control holder's keys reach croft, so with one control
        // holder (or one client) the invoker is known. With several, the
        // typing attribution can race another writer's keys, so refuse
        // rather than disconnect the wrong client: the chord, caught by the
        // attach client itself, always detaches its own client.
        let Some(id) = crate::session_host::sole_detach_target(&self.session_participants) else {
            self.status = String::from(
                "Several clients can type here: press Cmd+K Shift+Q in the client to leave, or use Session: Participants (Cmd+K A)",
            );
            return;
        };
        let name = self
            .session_participants
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| format!("participant {id}"));
        let Some(channel) = self.session_channel.as_mut() else {
            return;
        };
        self.status = if channel.kick(id) {
            format!("{name} detached; the session keeps running")
        } else {
            String::from("Session host unreachable")
        };
    }

    /// Second-level picker for one participant: grant or revoke write
    /// control, or disconnect them. Safe to expose to every attacher: a
    /// read-only guest's keystrokes are dropped at the session host, so any
    /// key that reaches this UI came from a control-holding client.
    pub(super) fn open_participant_actions(&mut self, id: u64) {
        let Some(p) = self.session_participants.iter().find(|p| p.id == id) else {
            return;
        };
        use crate::widgets::list_picker::{ListPicker, ListPurpose, ListRow};
        let control_row = if p.control {
            ListRow {
                id: format!("revoke:{id}"),
                label: String::from("Revoke write control"),
            }
        } else {
            ListRow {
                id: format!("grant:{id}"),
                label: String::from("Grant write control"),
            }
        };
        let rows = vec![
            control_row,
            ListRow {
                id: format!("kick:{id}"),
                label: String::from("Disconnect"),
            },
        ];
        let picker = ListPicker::new(ListPurpose::SessionParticipantAction, p.name.clone(), rows);
        self.open_list_picker(picker, "No actions");
    }

    /// Send a participant action to the session host and report it. The
    /// roster update comes back through the presence poll.
    pub(super) fn run_participant_action(&mut self, verb: ParticipantVerb, id: u64) {
        let name = self
            .session_participants
            .iter()
            .find(|p| p.id == id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| format!("participant {id}"));
        let Some(channel) = self.session_channel.as_mut() else {
            return;
        };
        let ok = match verb {
            ParticipantVerb::Grant => channel.set_control(id, true),
            ParticipantVerb::Revoke => channel.set_control(id, false),
            ParticipantVerb::Deny => channel.deny_control(id),
            ParticipantVerb::Kick => channel.kick(id),
        };
        self.status = if ok {
            match verb {
                ParticipantVerb::Grant => format!("Granted write control to {name}"),
                ParticipantVerb::Revoke => format!("Revoked write control from {name}"),
                ParticipantVerb::Deny => format!("Denied write control request from {name}"),
                ParticipantVerb::Kick => format!("Disconnected {name}"),
            }
        } else {
            String::from("Session host unreachable")
        };
    }

    /// Poll the session host's presence sidecar (multiplayer roster): a stat
    /// every 500ms, reparse only when the mtime moves. Surfaces joins and
    /// leaves in the status line and keeps an open participants picker live.
    pub(super) fn poll_session_presence(&mut self) -> bool {
        const INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);
        if self.session_channel.is_none() {
            return false;
        }
        if self.last_session_presence_poll.elapsed() < INTERVAL {
            return false;
        }
        // A host swap (#238) tears this privileged channel down while the
        // session lives on under the successor host. The socket and token in
        // the environment are still valid - the successor inherited both -
        // so revival is just authenticating again, throttled by this poll's
        // own interval.
        if self.session_channel.as_ref().is_some_and(|c| c.is_dead())
            && let Some(fresh) = crate::session_host::InnerChannel::from_env()
        {
            self.session_channel = Some(fresh);
        }
        let Some(channel) = self.session_channel.as_ref() else {
            return false;
        };
        let socket_path = channel.socket.clone();
        self.last_session_presence_poll = std::time::Instant::now();
        if !crate::startup_gate::first_frame_pending() {
            self.refresh_session_instance_meta(&socket_path);
        }
        let Some(channel) = self.session_channel.as_ref() else {
            return false;
        };
        // #238: the serve wrapper normally re-execs itself into an updated
        // binary, carrying the session along - the marker appears only when
        // that handoff could not happen (exec failed, no handoff fds), so
        // the host is stuck on the old image and the one recovery is a
        // fresh host, which a detach + reattach of the last participant
        // produces. Checked before the presence-mtime early-return: a
        // roster that never changes must not hide the hint.
        let mut host_stale_raised = false;
        if !self.session_host_stale_seen && channel.stale_marker.exists() {
            self.session_host_stale_seen = true;
            host_stale_raised = true;
            self.status = String::from(
                "Session host runs a pre-update binary; detach and reattach (all participants) to pick up the update",
            );
        }
        let path = channel.presence.clone();
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        if mtime == self.session_presence_mtime {
            return host_stale_raised;
        }
        self.session_presence_mtime = mtime;
        let roster = crate::session_host::read_presence(&path).unwrap_or_default();
        // A client older than this session is told here, in croft's own
        // status line, never over its screen (#626, #652). The reference is
        // the newer of this croft and its host: a host swap moves the host
        // past this croft until the updater relaunches it, and a client
        // still on the old binary is then out of date even though it
        // matches us. Raised only
        // when the notice changes (a client resizing churns the roster), and
        // decided before the unchanged-roster return, since a swap can leave
        // the roster identical while the host's version moved.
        let host_version = crate::session_host::read_host_version(&channel.host_version);
        let reference = crate::session_host::session_version(
            env!("CARGO_PKG_VERSION"),
            host_version.as_deref(),
        );
        let stale = crate::session_host::stale_client_notice_on_change(
            self.session_stale_notice.as_deref(),
            &roster,
            reference,
        );
        let notice = crate::session_host::stale_client_notice(&roster, reference);
        // Once no client is old, the line that says one is goes too (#3322).
        if notice.is_none() && self.session_stale_notice.as_ref() == Some(&self.status) {
            self.status.clear();
            host_stale_raised = true;
        }
        self.session_stale_notice = notice;
        if roster == self.session_participants {
            // Unchanged roster: redraw only for a newly raised notice.
            let Some(notice) = stale else {
                return host_stale_raised;
            };
            self.status = notice;
            return true;
        }
        self.apply_session_roster(roster, stale);
        // Keep an open participants picker live without wiping the user's
        // typed filter, highlight, or scroll (any client resizing churns the
        // roster within the poll window; a naive rebuild would reset it).
        if let Some(p) = self.list_picker.as_ref()
            && p.purpose == crate::widgets::list_picker::ListPurpose::SessionParticipant
        {
            let (query, cursor, selected, scroll) =
                (p.query.clone(), p.cursor, p.selected, p.scroll);
            self.open_participants_picker();
            if let Some(p) = self.list_picker.as_mut() {
                let last = p.rows.len().saturating_sub(1);
                p.query = query;
                p.cursor = cursor;
                p.selected = selected.min(last);
                p.scroll = scroll.min(last);
            }
        }
        true
    }

    /// Refresh the `<socket>.meta.json` sidecar beside this session's socket
    /// whenever workspace metadata (branch, active file, terminals, agents,
    /// pending approvals, or frame size) changed since the last write.
    fn refresh_session_instance_meta(&mut self, socket: &Path) {
        let root = self.workspace_root().to_path_buf();
        let name = root
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("croft")
            .to_string();
        let active_file = self
            .editor
            .editors
            .get(self.editor.active_index())
            .and_then(|ed| ed.path.as_ref())
            .map(|p| p.strip_prefix(&root).unwrap_or(p).display().to_string());
        let agents = self
            .terminals
            .iter()
            .filter_map(|t| t.agent())
            .map(|a| crate::session_host::AgentBadge {
                name: a.name.clone(),
                status: match a.status {
                    crate::agents::AgentStatus::Working => String::from("working"),
                    crate::agents::AgentStatus::Waiting => String::from("waiting"),
                    crate::agents::AgentStatus::Idle => String::from("idle"),
                },
            })
            .collect();
        let pending_approvals = self.approvals.len() + usize::from(self.approval_ui.is_some());
        let comparable = crate::session_host::InstanceMeta {
            workspace: root.display().to_string(),
            name,
            branch: self.source_control.status.branch.clone(),
            active_file,
            terminal_count: self.terminals.len(),
            agents,
            pending_approvals,
            cols: self.last_frame_area.width,
            rows: self.last_frame_area.height,
            updated_unix: 0,
            local_attached: false,
            persistent: false,
        };
        if self.session_meta_written.as_ref() == Some(&comparable) {
            return;
        }
        self.session_meta_written = Some(comparable.clone());
        let mut to_write = comparable;
        to_write.updated_unix = crate::session::now_unix();
        crate::session_host::write_instance_meta(socket, &to_write);
    }

    /// Update `self.session_participants` and the status bar from a changed
    /// presence roster (#977). Never posts `"A participant detached (0
    /// attached)"` when the last client leaves (no one is attached to see it);
    /// clears stale participant notices on empty and announces reattachment
    /// when a client comes back.
    pub(super) fn apply_session_roster(
        &mut self,
        roster: Vec<crate::session_host::Participant>,
        stale: Option<String>,
    ) {
        let before = self.session_participants.len();
        let after = roster.len();
        let all_replaced = before > 0
            && after > 0
            && !roster
                .iter()
                .any(|p| self.session_participants.iter().any(|old| old.id == p.id));
        self.session_participants = roster;
        if after == 0 && before > 0 {
            self.session_detached_empty = true;
            if self.status.starts_with("A participant ") {
                self.status = String::from("Ready");
            }
        } else if (before == 0 && after > 0 && std::mem::take(&mut self.session_detached_empty))
            || all_replaced
        {
            self.session_detached_empty = false;
            self.status = if after > 1 {
                format!("Reattached to the session ({after} attached)")
            } else {
                String::from("Reattached to the session")
            };
        } else if after > before && before > 0 {
            self.status = format!("A participant attached read-only ({after} attached)");
        } else if after < before && after > 0 {
            self.status = format!("A participant detached ({after} attached)");
        }
        if let Some(notice) = stale {
            self.status = notice;
        }
    }

    /// Drain typing attribution and write-control requests from the session
    /// host: when the typing participant changes, hand the shared cursor over
    /// (stash the previous typist's caret, restore the new one's); when a
    /// read-only participant requests control, notify the holder and offer a
    /// Grant / Deny picker (#1044).
    pub(super) fn poll_session_typing(&mut self) -> bool {
        let Some(channel) = self.session_channel.as_mut() else {
            return false;
        };
        let typists = channel.drain_typing();
        let mut changed = false;
        for id in typists {
            if self.session_typist != Some(id) {
                self.apply_typist_change(id);
                changed = true;
            }
        }
        if !self.popup_open()
            && let Some((id, name)) = self
                .session_channel
                .as_mut()
                .and_then(|c| c.next_control_request())
        {
            use crate::widgets::list_picker::{ListPicker, ListPurpose, ListRow};
            let name: String = name.chars().filter(|c| !c.is_control()).take(48).collect();
            // Enter may already be on its way to the editor when an unsolicited
            // request arrives. Sharing write access needs a deliberate choice.
            let picker = ListPicker::new(
                ListPurpose::SessionParticipantAction,
                format!("{name} wants write control"),
                vec![
                    ListRow {
                        id: format!("deny:{id}"),
                        label: String::from("Deny"),
                    },
                    ListRow {
                        id: format!("grant:{id}"),
                        label: String::from("Grant write control"),
                    },
                ],
            );
            self.open_list_picker(picker, "No actions");
            changed = true;
        }
        changed
    }

    /// Participant `id` is typing now: park the previous typist's caret and
    /// move the shared cursor back to where `id` last was (same file only;
    /// a caret parked in another file just renders there as a ghost once
    /// that file is active again).
    pub(super) fn apply_typist_change(&mut self, id: u64) {
        let path = self.editor.path.clone();
        if let (Some(prev), Some(path)) = (self.session_typist, path.as_ref()) {
            self.session_carets.insert(
                prev,
                SessionCaret {
                    path: path.clone(),
                    row: self.editor.cursor_row,
                    col: self.editor.cursor_col,
                },
            );
        }
        self.session_typist = Some(id);
        if let (Some(parked), Some(path)) = (self.session_carets.get(&id), path.as_ref())
            && parked.path == *path
            && !self.editor.lines.is_empty()
        {
            let row = parked.row.min(self.editor.lines.len() - 1);
            let col = parked.col.min(self.editor.lines[row].chars().count());
            self.editor.cursor_row = row;
            self.editor.cursor_col = col;
        }
    }

    /// Tear down a seated host and what hangs off it: its parked caret, the
    /// comment boxes, the turn counters.
    fn drop_navigator_host(&mut self, host: crate::pair_host::PairHost) {
        // Drop tears the seat down; its parked caret goes with it.
        let sites = host.caret_sites();
        self.collab.carets.retain(|s, _| !sites.contains(s));
        drop(host);
        self.pair.navigator_notes.clear();
        self.clear_navigator_visuals();
        self.pair.commentary_buf.clear();
        self.pair.turn_origin = None;
        self.pair.thinking.clear();
        self.thinking_popup = None;
        // The turn counters die with the seat: leaking them made
        // the NEXT seat's first TurnDone report a dead seat's notes.
        self.pair.notes_this_turn = 0;
        self.pair.last_noted_file = None;
        self.pair.noted_files.clear();
        self.pair.seated_for = None;
        self.pair.reply_note = None;
        self.reply_waiting = None;
        self.editor.comment_focus = None;
    }

    /// Palette: choose the navigator's model from the model lists of every
    /// server in `providers.toml` (or, without that file, of the seat's own
    /// endpoint). The fetches run off the UI thread;
    /// [`Self::poll_navigator_models`] opens the picker when they land.
    pub(super) fn choose_navigator_model(&mut self) {
        let record = crate::session::read_pair_record(&self.pair.record_path);
        self.pair.models_source = record
            .as_ref()
            .map(|r| (self.pair.record_path.clone(), seat_key(r)));
        let mut servers: Vec<(String, String)> = crate::pair::providers::load()
            .into_iter()
            .map(|p| (p.name, p.base_url))
            .collect();
        if servers.is_empty() {
            let base = record
                .as_ref()
                .filter(|r| r.provider.as_deref() == Some("local"))
                .and_then(|r| r.base_url.clone());
            let Some(base) = base else {
                self.status = String::from(
                    "Navigator: choosing a model needs a local endpoint seat \
                     (croft pair --provider local --base-url <url> --model <name>) \
                     or a providers.toml",
                );
                return;
            };
            servers.push((String::new(), base));
        }
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let handles: Vec<_> = servers
                .into_iter()
                .map(|(name, base)| {
                    std::thread::spawn(move || {
                        let models = crate::pair::models::fetch(&base);
                        // Later turns learn the wire and limits from the same
                        // list; a list that failed earlier no longer stands.
                        if let Ok(list) = &models {
                            crate::pair::models::publish(&base, list);
                        }
                        ServerModels { name, base, models }
                    })
                })
                .collect();
            let all: Vec<_> = handles.into_iter().filter_map(|h| h.join().ok()).collect();
            let _ = tx.send(all);
        });
        self.pair.models_rx = Some(rx);
        self.status = String::from("Navigator: fetching the model list...");
    }

    /// The model list fetches finished: open the picker (or say why not).
    pub(super) fn poll_navigator_models(&mut self) -> bool {
        use std::sync::mpsc::TryRecvError;
        let Some(rx) = &self.pair.models_rx else {
            return false;
        };
        let servers = match rx.try_recv() {
            Ok(servers) => servers,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => Vec::new(),
        };
        self.pair.models_rx = None;
        let current = crate::session::read_pair_record(&self.pair.record_path)
            .map(|r| (self.pair.record_path.clone(), seat_key(&r)));
        if current != self.pair.models_source {
            self.status = String::from("Navigator: the endpoint changed, refresh the model list");
            return true;
        }
        let failed: Vec<String> = servers
            .iter()
            .filter_map(|s| {
                s.models
                    .as_ref()
                    .err()
                    .map(|e| format!("{}: {e}", s.label()))
            })
            .collect();
        if servers.iter().all(|s| s.models.is_err()) {
            self.status = match failed.first() {
                Some(e) if failed.len() == 1 => format!("Navigator: cannot list models: {e}"),
                Some(_) => format!("Navigator: cannot list models: {}", failed.join("; ")),
                None => String::from("Navigator: cannot list models: the request failed"),
            };
            if !failed.is_empty() {
                self.show_error_card("Navigator: cannot list models", &failed.join("\n"));
            }
            return true;
        }
        self.open_navigator_model_picker(&servers);
        if !failed.is_empty() {
            self.status = format!("Navigator: not listed - {}", failed.join("; "));
        }
        true
    }

    /// The picker over every server's usable chat models, the seat's
    /// current one marked and pre-selected. With a list of servers each row
    /// starts with its server's name.
    pub(super) fn open_navigator_model_picker(&mut self, servers: &[ServerModels]) {
        use crate::widgets::list_picker::{ListPicker, ListPurpose, ListRow};
        let record = crate::session::read_pair_record(&self.pair.record_path);
        if self.pair.models_source.is_none() {
            self.pair.models_source = record
                .as_ref()
                .map(|r| (self.pair.record_path.clone(), seat_key(r)));
        }
        self.pair.model_endpoints = servers
            .iter()
            .map(|s| (s.name.clone(), s.base.clone()))
            .collect();
        let current_model = record.as_ref().and_then(|r| r.model.clone());
        let current_base = record.as_ref().and_then(|r| r.base_url.clone());
        let listed = crate::pair::providers::load();
        let same_server = |base: &str| {
            current_base.as_deref().is_some_and(|c| {
                crate::pair::providers::for_base(&listed, c)
                    == crate::pair::providers::for_base(&listed, base)
                    && (c.trim_end_matches('/') == base.trim_end_matches('/')
                        || crate::pair::providers::for_base(&listed, c).is_some())
            })
        };
        let mut entries: Vec<(&ServerModels, &crate::pair::models::ModelInfo)> = Vec::new();
        for s in servers {
            if let Ok(models) = &s.models {
                entries.extend(models.iter().filter(|m| m.usable()).map(|m| (s, m)));
            }
        }
        let infos: Vec<&crate::pair::models::ModelInfo> = entries.iter().map(|(_, m)| *m).collect();
        let labels = crate::pair::models::aligned_labels(&infos);
        let name_w = servers
            .iter()
            .map(|s| s.name.chars().count())
            .max()
            .unwrap_or(0);
        let mut selected = 0;
        let rows: Vec<ListRow> = entries
            .iter()
            .zip(labels)
            .enumerate()
            .map(|(i, ((s, m), label))| {
                let is_current =
                    current_model.as_deref() == Some(m.id.as_str()) && same_server(&s.base);
                if is_current {
                    selected = i;
                }
                let server = if name_w > 0 {
                    format!("{:<name_w$}  ", s.name)
                } else {
                    String::new()
                };
                ListRow {
                    id: format!("{}\u{1}{}", s.name, m.id),
                    label: format!("{}{server}{label}", if is_current { "● " } else { "  " }),
                }
            })
            .collect();
        let mut picker = ListPicker::new(ListPurpose::NavigatorModel, "Navigator Model", rows);
        picker.selected = selected;
        self.open_list_picker(picker, "Navigator: the servers list no usable chat models");
    }

    /// Record `model` as the navigator's and reseat it on the new one.
    pub(super) fn set_navigator_model(&mut self, row_id: &str) {
        // A picker row is "<server>\u{1}<model>"; the server is empty
        // without a providers.toml.
        let (server, model) = row_id.split_once('\u{1}').unwrap_or(("", row_id));
        let existing = crate::session::read_pair_record(&self.pair.record_path);
        let fresh = existing.is_none();
        let Some(mut record) = existing.or_else(|| {
            // No seat yet, but a server was chosen from providers.toml: the
            // choice itself seats the navigator there, so `croft pair` is not
            // needed first.
            (!server.is_empty()).then(|| crate::session::PairRecord {
                model: None,
                name: server.to_string(),
                enabled: true,
                task: None,
                provider: Some(String::from("local")),
                base_url: None,
                context: None,
                tuning: Default::default(),
            })
        }) else {
            self.status = String::from("Navigator: no seat is configured");
            return;
        };
        // The list was fetched for this very seat; with no seat on file the
        // list had none either (a pick from providers.toml seats a new one).
        let expected = (!fresh).then(|| (self.pair.record_path.clone(), seat_key(&record)));
        if self.pair.models_source != expected {
            self.status = String::from("Navigator: the endpoint changed, refresh the model list");
            return;
        }
        if !server.is_empty() {
            let Some(p) = crate::pair::providers::find(server) else {
                self.status = format!("Navigator: {server} is no longer in providers.toml");
                return;
            };
            if !self
                .pair
                .model_endpoints
                .iter()
                .any(|(name, base)| name == server && base == &p.base_url)
            {
                self.status =
                    String::from("Navigator: the endpoint changed, refresh the model list");
                return;
            }
            // A server switch starts that server fresh: its address, limits
            // and wire, never the previous one's.
            // The caret wears the server's name, unless the user picked a
            // name of their own (anything but a default or another server's).
            let stock = matches!(record.name.as_str(), "" | "claude" | "local")
                || crate::pair::providers::find(&record.name).is_some();
            if stock {
                record.name = server.to_string();
            }
            record.provider = Some(String::from("local"));
            record.base_url = Some(p.base_url);
            record.context = p.context;
            record.tuning = p.tuning;
        }
        record.model = Some(model.to_string());
        if fresh && let Some(dir) = self.pair.record_path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = crate::session::write_pair_record(&self.pair.record_path, &record) {
            self.status = format!("Navigator: cannot save the model: {e}");
            return;
        }
        if let Some(host) = self.pair.host.take() {
            self.drop_navigator_host(host);
        }
        self.pair.navigator_down = false;
        self.pair.last_check = None; // reseat on the new model this tick
        self.status = if record.enabled {
            format!("Navigator model: {model}; reseating")
        } else {
            format!("Navigator model: {model} (the navigator is off)")
        };
    }

    /// The resident navigator's activation check (docs/MULTIPLAYER.md):
    /// stat the workspace's pair record on a 1s cadence, seat or unseat the
    /// pilot on `enabled` transitions, and — on a plain launch with no
    /// collab session — self-appoint the OWNER seat first, because only an
    /// owner answers the pilot's snapshot requests. Solo guests never host:
    /// the owner's croft does.
    pub(super) fn maybe_seat_navigator(&mut self) -> bool {
        // Seating reads the conversation history and spawns the CLI: none of
        // it belongs before the first frame.
        if crate::startup_gate::first_frame_pending() {
            return false;
        }
        let due = self
            .pair
            .last_check
            .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(1));
        if !due {
            return false;
        }
        self.pair.last_check = Some(std::time::Instant::now());
        // A rewritten record re-arms seating: after a failed seat the user
        // re-runs `croft pair`, and the CLI promises "a running croft seats
        // it within a second" — but an enabled→enabled rewrite has no other
        // observable transition. The record's BYTES are the signal (every
        // write stamps them, and mtime misses a same-grain rewrite on a
        // coarse-timestamp filesystem).
        // An older croft's record moves over here, before the first read:
        // only a missing record is worth the extra look.
        let raw = std::fs::read(&self.pair.record_path).ok().or_else(|| {
            crate::session::migrate_legacy_pair_record(&self.pair.record_path);
            std::fs::read(&self.pair.record_path).ok()
        });
        let record_changed = self.pair.last_record_raw != raw;
        if record_changed {
            if self.pair.last_record_raw.is_some() {
                self.pair.navigator_down = false;
            }
            self.pair.last_record_raw = raw.clone();
            self.pair.inline_recheck = true;
        }
        let record: Option<crate::session::PairRecord> = raw
            .as_deref()
            .and_then(|bytes| serde_json::from_slice(bytes).ok());
        // The wire and reply cap travel with each turn. A different
        // context window changes the seat itself.
        if record_changed && let Some(r) = &record {
            crate::pair::local::configure(&r.tuning);
        }
        let want = record.as_ref().is_some_and(|r| r.enabled);
        if !want {
            // Deactivation clears the death latch, so `croft pair --off`
            // then `croft pair` (or a palette off/on) re-activates.
            self.pair.navigator_down = false;
            self.pair.lock_denied = None;
            // A fix stream cannot outlive the seat: with the navigator
            // deactivated no TurnDone can arrive, and a marker left here
            // spun the row (and woke the renderer) forever (#374 review).
            self.clear_problem_fix();
            if let Some(host) = self.pair.host.take() {
                self.drop_navigator_host(host);
                self.status = String::from("Navigator unseated");
                return true;
            }
            return false;
        }
        if self.pair.host.is_some() {
            // Another window may have chosen a different model or server in
            // the shared record, or a new context window was saved: this one
            // hosts the navigator, so it replaces its host (the single-host
            // lock stays held).
            let changed = record_changed
                && record
                    .as_ref()
                    .is_some_and(|r| self.pair.seated_for.as_ref() != Some(&seat_key(r)));
            if !changed {
                return false;
            }
            if let Some(host) = self.pair.host.take() {
                self.drop_navigator_host(host);
            }
            self.pair.navigator_down = false;
        }
        // A detached rollback may be blocked on the relay this very tick
        // needs to drain. Leave the app responsive and retry on the next poll.
        if crate::pair_host::retiring(&self.pair.socket) {
            return record_changed;
        }
        // The pilot died or failed to seat: do not respawn it every second.
        // The user re-activates (off/on) to try again; a fresh croft retries.
        if self.pair.navigator_down {
            return false;
        }
        if self
            .collab
            .config
            .as_ref()
            .is_some_and(|(_, role)| *role == crate::collab::CollabRole::Guest)
        {
            return false;
        }
        let record = record.expect("want implies a record");
        let mut self_appointed_now = false;
        if self.collab.config.is_none() {
            // Only one croft may self-appoint owner per workspace: two owners
            // would both claim site id 1 and corrupt the shared buffer. Claim
            // the single-host lock first; if another croft holds it, do not
            // host (keep checking — take over when that croft exits).
            if self.pair.host_lock.is_none() {
                match crate::session::try_acquire_pair_host_lock(&self.pair.host_lock_path) {
                    Ok(lock) => {
                        self.pair.host_lock = Some(lock);
                        self.pair.lock_denied = None;
                    }
                    Err(e) => {
                        // Announced ONCE per reason: the takeover poll keeps
                        // running every second, and re-announcing clobbered
                        // the window's status line forever at a 1 Hz repaint.
                        let denial = match &e {
                            crate::session::PairHostLockError::Busy => PairLockDenial::Busy,
                            crate::session::PairHostLockError::Io(_) => PairLockDenial::Io,
                        };
                        if self.pair.lock_denied == Some(denial) {
                            return false;
                        }
                        self.pair.lock_denied = Some(denial);
                        // Busy and unopenable read the same from here (no
                        // host this tick, poll again) but not to the user:
                        // one has a window to close, the other has a path
                        // to fix and no window anywhere (#337).
                        self.status = match e {
                            crate::session::PairHostLockError::Busy => format!(
                                "Navigator '{}' is hosted by another croft window in this workspace",
                                record.name
                            ),
                            crate::session::PairHostLockError::Io(e) => format!(
                                "Navigator '{}': cannot open host lock {}: {e}",
                                record.name,
                                self.pair.host_lock_path.display()
                            ),
                        };
                        return true;
                    }
                }
            }
            if let Err(e) = crate::collab::ensure_relay(&self.pair.socket) {
                self.status = format!("Navigator: relay failed: {e}");
                // The spawn failure's sibling: this window holds the lock
                // but cannot host without a relay. Release it so another
                // window can try; this one retries next second and may
                // re-acquire.
                self.pair.host_lock = None;
                return true;
            }
            self.collab.config = Some((self.pair.socket.clone(), crate::collab::CollabRole::Owner));
            self.collab.last_connect = None; // connect this tick, not in 2s
            self_appointed_now = true;
        }
        let cfg = crate::pair::PairConfig {
            socket: self.pair.socket.clone(),
            workspace: self.tree.root.clone(),
            name: record.name.clone(),
            model: record.model.clone(),
            // Resident seating never replays a task: a persisted task would
            // re-execute on every launch, and an @file task would freeze the
            // UI thread on seat (the owner that must serve the file is this
            // very thread). Instructions come from Cmd+K Q. The --repl driver
            // still takes a one-shot task via PairConfig directly.
            task: None,
            provider: crate::pair::Provider::from_record(
                record.provider.as_deref(),
                record.base_url.as_deref(),
            )
            .with_context(record.context),
        };
        crate::pair::local::configure(&record.tuning);
        #[cfg(test)]
        let spawned = match &self.pair.spawn_override {
            Some(spawn) => spawn(&cfg),
            None => crate::pair_host::PairHost::spawn(cfg),
        };
        #[cfg(not(test))]
        let spawned = crate::pair_host::PairHost::spawn(cfg);
        match spawned {
            Ok(host) => {
                self.status = format!(
                    "Navigator '{}' seated (Cmd+K Q asks, Cmd+K Y yields)",
                    host.title()
                );
                self.pair.host = Some(host);
                self.pair.seated_for = Some(seat_key(&record));
            }
            Err(e) => {
                self.status = format!("Navigator failed to seat: {e}");
                self.pair.navigator_down = true; // no 1s retry storm
                if self_appointed_now {
                    // A window that cannot host must not block one that can:
                    // undo the self-appointment made moments ago (nothing
                    // has connected yet within this same call) and release
                    // the lock so another croft may claim the seat. A host
                    // whose PILOT died later keeps both — it is still the
                    // live collab owner and re-seats on re-activation.
                    self.collab.config = None;
                    self.pair.host_lock = None;
                }
            }
        }
        true
    }

    /// Drain the navigator's per-tick events: commentary to the Navigator
    /// OUTPUT channel, note/turn/death news to the status line, and the
    /// active file's note snapshot for the gutter marks and popup.
    pub(super) fn poll_pair(&mut self) -> bool {
        let Some(host) = self.pair.host.as_mut() else {
            return false;
        };
        let name = host.name().to_string();
        let events = host.poll();
        let mut changed = !events.is_empty();
        let mut died = false;
        for event in events {
            match event {
                crate::pair::PairEvent::Commentary(text) => {
                    // The navigator's voice is its comment boxes: prose
                    // accumulates and lands as one box when the turn ends.
                    if !text.trim().is_empty() {
                        if !self.pair.commentary_buf.is_empty() {
                            self.pair.commentary_buf.push('\n');
                        }
                        self.pair.commentary_buf.push_str(text.trim_end());
                    }
                }
                crate::pair::PairEvent::Thinking(text) => {
                    if let Some(popup) = self.thinking_popup.as_mut() {
                        popup.set_text(&text);
                    }
                    self.pair.thinking = text;
                }
                crate::pair::PairEvent::NoteAdded { file, row, body } => {
                    let snippet: String = body.chars().take(60).collect();
                    self.status = format!("{name} commented on {file}:{}: {snippet}", row + 1);
                    self.pair.notes_this_turn += 1;
                    self.pair.noted_files.insert(file.clone());
                    self.pair.last_noted_file = Some(file);
                }
                crate::pair::PairEvent::TurnDone { cancelled, failed } => {
                    let mut notes = std::mem::take(&mut self.pair.notes_this_turn);
                    let mut files = std::mem::take(&mut self.pair.noted_files);
                    let file = self.pair.last_noted_file.take();
                    let prose = std::mem::take(&mut self.pair.commentary_buf);
                    let origin = self.pair.turn_origin.take();
                    if self.pair.thinking.is_empty() {
                        self.thinking_popup = None;
                    }
                    let reply_note = self.pair.reply_note.take();
                    self.reply_waiting = None;
                    // Whatever the outcome, the fix turn is over: the row's
                    // spinner stops, and the LSP's next publish decides
                    // whether the row itself goes (#374).
                    self.clear_problem_fix();
                    if !cancelled && !prose.trim().is_empty() {
                        // Anchor the turn's prose at its invocation point (or
                        // where it last commented). A file that is not live
                        // any more falls back to the OUTPUT channel rather
                        // than losing the navigator's words.
                        let anchor = origin.or_else(|| {
                            file.clone().map(|f| {
                                // The caret row only means something in the
                                // file it is in: pairing the last-noted
                                // file with the ACTIVE tab's cursor row
                                // anchored the box at an unrelated line.
                                // Any other file clamps to its end.
                                let same = self
                                    .editor
                                    .path
                                    .as_ref()
                                    .and_then(|p| collab_file_key(&self.tree.root, p))
                                    .is_some_and(|active| active == f);
                                let row = if same {
                                    self.editor.cursor_row
                                } else {
                                    usize::MAX
                                };
                                (f, row)
                            })
                        });
                        // A reply's answer continues the thread it answers.
                        // When the append fails (the shared lock stayed busy, or
                        // the box was ignored meanwhile) the answer is not lost:
                        // it falls through to OUTPUT below.
                        let mut appended = false;
                        let landed_id = match (reply_note, &self.pair.host) {
                            (Some(id), Some(h)) if h.append_to_note(id, prose.trim()) => {
                                appended = true;
                                Some(id)
                            }
                            _ => anchor.as_ref().and_then(|(f, row)| {
                                self.pair
                                    .host
                                    .as_ref()
                                    .and_then(|h| h.add_note_now(f, *row, prose.trim()))
                            }),
                        };
                        // Scroll the answer into view: it lands below the
                        // caret and sat off screen until the caret moved.
                        if landed_id.is_some() {
                            self.reveal_box = landed_id;
                        }
                        let landed = landed_id;
                        match (landed, anchor) {
                            (Some(_), None) if appended => {}
                            (Some(_), Some((f, _))) => {
                                notes += 1;
                                files.insert(f);
                            }
                            _ => {
                                for line in prose.lines().filter(|l| !l.trim().is_empty()) {
                                    crate::output::push(
                                        "Navigator",
                                        crate::output::OutputLevel::Info,
                                        line,
                                    );
                                }
                            }
                        }
                    }
                    let visual =
                        !cancelled && failed.is_none() && self.pair.visuals.receive(&prose);
                    self.status = if cancelled {
                        format!("{name}: turn cancelled")
                    } else if let Some(err) = failed {
                        let short: String = err.chars().take(80).collect();
                        self.show_error_card(&format!("{name}: turn failed"), &err);
                        format!("{name}: turn failed: {short}")
                    } else if visual {
                        let chord = crate::command_registry::platform_hint(
                            crate::command_registry::Command::NavigatorVisualize.keybinding_hint(),
                        );
                        format!("{name} · visualization ready · {chord} to review")
                    } else if notes > 0 {
                        format!(
                            "{name} finished: {} · F4 to review",
                            turn_note_summary(notes, &files)
                        )
                    } else {
                        format!("{name} finished its turn")
                    };
                }
                crate::pair::PairEvent::Died(reason) => {
                    self.status = format!("Navigator: {reason}");
                    died = true;
                }
            }
        }
        if died {
            let sites = self
                .pair
                .host
                .take()
                .map(|h| h.caret_sites())
                .unwrap_or_default();
            self.collab.carets.retain(|s, _| !sites.contains(s));
            self.pair.navigator_notes.clear();
            self.clear_navigator_visuals();
            self.pair.commentary_buf.clear();
            self.pair.turn_origin = None;
            self.pair.thinking.clear();
            self.thinking_popup = None;
            self.pair.reply_note = None;
            self.reply_waiting = None;
            self.clear_problem_fix();
            // The turn counters die with the seat (see the unseat twin).
            self.pair.notes_this_turn = 0;
            self.pair.last_noted_file = None;
            self.pair.noted_files.clear();
            self.editor.comment_focus = None;
            self.pair.navigator_down = true; // no auto-respawn; re-activate to retry
            return true;
        }
        // Refresh the active file's snapshot every tick: rows move under
        // concurrent edits without any new event arriving.
        if let Some(file) = self
            .editor
            .path
            .as_ref()
            .and_then(|p| collab_file_key(&self.tree.root, p))
            && let Some(host) = &self.pair.host
        {
            let snap = host.notes_snapshot(&file);
            if self.pair.navigator_notes.get(&file) != Some(&snap) {
                self.pair.navigator_notes.insert(file, snap);
                changed = true;
            }
        }
        changed
    }

    /// Open the ask box: an instruction input for the resident navigator,
    /// scoped to a 0-based inclusive line `range` of the active file, with
    /// `selection` carrying selected text when the scope came from one.
    /// Cmd+K Q, the gutter menu, and the body menu all land here.
    pub(super) fn open_ask_navigator(&mut self, range: (usize, usize), selection: String) {
        let Some(host) = &self.pair.host else {
            self.status =
                String::from("Navigator is not active (run croft pair in this workspace)");
            return;
        };
        if host.is_busy() {
            self.status = format!("{} is mid-turn; wait for it to finish", host.name());
            return;
        }
        let key = self
            .editor
            .path
            .as_ref()
            .and_then(|p| collab_file_key(&self.tree.root, p));
        let file = match key {
            Some(f) => f,
            // Outside the workspace (a system header, a dependency): only a
            // selection can be asked about; it goes out read-only under its
            // absolute path, which no workspace key can be.
            None if !selection.is_empty() => match self.editor.path.as_ref() {
                Some(p) => p.to_string_lossy().into_owned(),
                None => {
                    self.status = String::from("Ask Navigator: no active file");
                    return;
                }
            },
            None => {
                self.status = String::from(
                    "Ask Navigator: this file is outside the workspace; select a fragment to ask about it",
                );
                return;
            }
        };
        let scope = if range.0 == range.1 {
            format!("line {}", range.0 + 1)
        } else {
            format!("lines {}-{}", range.0 + 1, range.1 + 1)
        };
        self.open_input_prompt(crate::widgets::input_prompt::InputPrompt::new(
            crate::widgets::input_prompt::InputPurpose::AskNavigator {
                file: file.clone(),
                range,
                selection,
            },
            format!("Ask {} · {file} · {scope}", host.name()),
            "What should it look at or do?",
        ));
    }

    /// Cmd+K Y: hand the navigator the floor on the active file. The turn
    /// is comment-only (host-enforced): its say lands as anchored notes and
    /// commentary, and it must ask before editing.
    pub(super) fn yield_to_navigator(&mut self) {
        let Some(host) = &self.pair.host else {
            self.status =
                String::from("Navigator is not active (run croft pair in this workspace)");
            return;
        };
        if host.is_busy() {
            self.status = format!("{} is mid-turn; wait for it to finish", host.name());
            return;
        }
        let Some(file) = self
            .editor
            .path
            .as_ref()
            .and_then(|p| collab_file_key(&self.tree.root, p))
        else {
            self.status = String::from("Yield: no active workspace file");
            return;
        };
        let content = self.editor.lines.join("\n");
        match host.send_yield_turn(&file, &content) {
            Ok(()) => {
                self.status = format!("Yielded {file} to {} (comment-only turn)", host.name());
                // Anchor the turn's prose commentary at the caret.
                self.begin_navigator_turn(file, self.editor.cursor_row);
            }
            Err(e) => self.status = format!("Yield failed: {e}"),
        }
    }

    /// Proactive navigator look (docs/MULTIPLAYER.md): when the driver
    /// completes a NEW construct in the active file (tree-sitter judged —
    /// half-typed code never parses as one) and pauses typing, the seated
    /// navigator takes the same comment-only turn Cmd+K Y hands it, anchored
    /// at the new construct. Only files the navigator has already looked at
    /// re-engage it (this is RE-engagement, not ambush), and a buffer state
    /// is scanned at most once. Runs once per frame tick; true = turn sent.
    pub(super) fn tick_proactive_navigator(&mut self) -> bool {
        if !self.pair.proactive_navigator_enabled {
            return false;
        }
        let Some(host) = &self.pair.host else {
            return false;
        };
        if host.is_busy() || self.editor.comment_focus.is_some() {
            return false;
        }
        // The user is mid-typing in a prompt (the ask box included):
        // stealing the seat now would make their Enter land on a busy host
        // and fail. Suppress WITHOUT consuming the scan latch below, so the
        // look fires once the prompt closes.
        if self.input_prompt.is_some() {
            return false;
        }
        let Some(edited) = self.editor.last_edit_at else {
            return false;
        };
        if edited.elapsed() < PROACTIVE_PAUSE {
            return false;
        }
        let Some(path) = self.editor.path.clone() else {
            return false;
        };
        let seq = self.editor.edit_seq;
        if self.pair.proactive_scanned.get(&path) == Some(&seq) {
            return false;
        }
        self.pair.proactive_scanned.insert(path.clone(), seq);
        let Some(file) = collab_file_key(&self.tree.root, &path) else {
            return false;
        };
        let Some(kind) = crate::highlight::lang_for_path(&path) else {
            return false;
        };
        let Some(old) = host.last_seen(&file) else {
            return false; // it never looked at this file; no self-invite
        };
        let content = self.editor.lines.join("\n");
        let Some(row) = crate::pair::proactive::new_construct_row(kind, &old, &content) else {
            return false;
        };
        match host.send_yield_turn(&file, &content) {
            Ok(()) => {
                self.status = format!("{} is taking a look at {file}:{}", host.name(), row + 1);
                self.begin_navigator_turn(file, row);
                true
            }
            Err(_) => false,
        }
    }

    /// Palette toggle for the proactive looks, persisted like the inline
    /// blame preference.
    pub(super) fn toggle_proactive_navigator(&mut self) {
        self.pair.proactive_navigator_enabled = !self.pair.proactive_navigator_enabled;
        self.status = if self.pair.proactive_navigator_enabled {
            String::from("Navigator proactive comments: on")
        } else {
            String::from("Navigator proactive comments: off")
        };
        let on = self.pair.proactive_navigator_enabled;
        let saved = if cfg!(test) {
            Ok(())
        } else {
            crate::prefs::save_proactive_navigator(on)
        };
        self.note_saved_setting(saved, |s| s.disable_proactive_navigator = !on);
    }

    /// Palette toggle: flip the workspace's pair record and let the next
    /// activation check seat or unseat the pilot (within a second).
    pub(super) fn toggle_navigator(&mut self) {
        let current = crate::session::read_pair_record(&self.pair.record_path);
        // With servers in providers.toml and no seat yet, "on" means choosing
        // where: the picker seats the navigator on the pick.
        if current.is_none() && !crate::pair::providers::load().is_empty() {
            self.choose_navigator_model();
            return;
        }
        let enabled = !current.as_ref().is_some_and(|r| r.enabled);
        let record = crate::session::PairRecord {
            model: current.as_ref().and_then(|r| r.model.clone()),
            name: current
                .as_ref()
                .map(|r| r.name.clone())
                .unwrap_or_else(|| String::from("claude")),
            enabled,
            task: None,
            // The seat's backend survives an off/on round trip: erasing it
            // silently reseated a local-only navigator on the cloud claude
            // CLI - with a model name claude does not even have.
            provider: current.as_ref().and_then(|r| r.provider.clone()),
            base_url: current.as_ref().and_then(|r| r.base_url.clone()),
            // The declared window survives too: without it a toggled seat
            // stops trimming and refusing oversized turns.
            context: current.as_ref().and_then(|r| r.context),
            tuning: current
                .as_ref()
                .map(|r| r.tuning.clone())
                .unwrap_or_default(),
        };
        if let Some(dir) = self.pair.record_path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match crate::session::write_pair_record(&self.pair.record_path, &record) {
            Ok(()) => {
                self.pair.last_check = None; // act on this tick, not in 1s
                self.status = if enabled {
                    format!("Navigator '{}' activated; seating", record.name)
                } else {
                    String::from("Navigator deactivated; unseating")
                };
            }
            Err(e) => self.status = format!("Navigator toggle failed: {e}"),
        }
    }

    /// Palette: drop every navigator comment — the pilot's anchors, the
    /// per-file snapshots, and the boxes they feed.
    pub(super) fn clear_navigator_notes(&mut self) {
        if let Some(host) = &self.pair.host {
            host.clear_notes();
        }
        self.pair.navigator_notes.clear();
        self.clear_navigator_visuals();
        self.editor.comment_boxes.clear();
        self.editor.comment_focus = None;
        self.status = String::from("Navigator comments cleared");
    }

    /// An accepted turn replaces the previous display before the first
    /// event arrives, including when the new model sends no reasoning.
    pub(super) fn begin_navigator_turn(&mut self, file: String, row: usize) {
        self.pair.turn_origin = Some((file, row));
        self.pair.thinking.clear();
        if let Some(popup) = &mut self.thinking_popup {
            popup.set_text("Waiting for the model's reasoning...");
            popup.follow_tail();
        }
    }

    /// **Navigator: Show Thinking**: the last turn's reasoning in its own
    /// popup (not the OUTPUT channel, which truncates long lines).
    pub(super) fn show_navigator_thinking(&mut self) {
        if self.thinking_popup.take().is_some() {
            return;
        }
        if self.pair.thinking.trim().is_empty() && self.pair.turn_origin.is_none() {
            self.status = String::from("Navigator: no reasoning from the last turn");
            return;
        }
        let area = self.editor.last_full_area;
        let anchor = (area.x + 2, area.y + 1);
        let mut popup =
            crate::widgets::hover_popup::HoverPopup::new(self.pair.thinking.clone(), anchor);
        if self.pair.thinking.trim().is_empty() {
            popup.set_text("Waiting for the model's reasoning...");
        }
        popup.scroll = u16::MAX;
        self.thinking_popup = Some(popup);
    }

    /// Palette: start the navigator's conversation over. The saved history
    /// goes (the local conversation, the claude session id), so do the
    /// comments, and the seat is replaced: its worker keeps the old
    /// conversation in memory until it is.
    pub(super) fn new_navigator_conversation(&mut self) {
        let Some(record) = crate::session::read_pair_record(&self.pair.record_path) else {
            self.status = String::from("Navigator: no seat is configured");
            return;
        };
        if self
            .collab
            .config
            .as_ref()
            .is_some_and(|(_, role)| *role == crate::collab::CollabRole::Guest)
        {
            self.status =
                String::from("Start a new conversation in the window hosting the navigator");
            return;
        }
        // If a different window owns the worker, deleting its files here
        // cannot clear its in-memory history. Hold ownership through reset.
        let _owner = if self.pair.host.is_none() && self.pair.host_lock.is_none() {
            if let Some(dir) = self.pair.host_lock_path.parent()
                && let Err(e) = std::fs::create_dir_all(dir)
            {
                self.status = format!("Navigator: cannot open the host directory ({e})");
                return;
            }
            match crate::session::try_acquire_pair_host_lock(&self.pair.host_lock_path) {
                Ok(lock) => Some(lock),
                Err(crate::session::PairHostLockError::Busy) => {
                    self.status = String::from(
                        "Start a new conversation in the window hosting the navigator",
                    );
                    return;
                }
                Err(crate::session::PairHostLockError::Io(e)) => {
                    self.status = format!("Navigator: cannot lock the workspace ({e})");
                    return;
                }
            }
        } else {
            None
        };
        // Dropping the host signals stop before the worker can commit
        // another turn. Forgetting also waits out any write already underway.
        if let Some(host) = self.pair.host.take() {
            self.drop_navigator_host(host);
        }
        let provider = crate::pair::Provider::from_record(
            record.provider.as_deref(),
            record.base_url.as_deref(),
        );
        let base = match &provider {
            crate::pair::Provider::Local { base_url, .. } => Some(base_url.as_str()),
            crate::pair::Provider::Claude => None,
        };
        if let Err(e) = crate::pair::forget_conversation(&self.tree.root, &record.name, base) {
            self.status = format!("Navigator: could not clear the saved conversation ({e})");
            return;
        }
        self.pair.seated_for = None;
        self.pair.navigator_down = false;
        self.pair.last_check = None;
        self.pair.thinking.clear();
        self.thinking_popup = None;
        self.clear_navigator_notes();
        self.status = String::from("Navigator: new conversation");
    }

    /// Phase D per-tick collab pump (docs/MULTIPLAYER.md): connect lazily,
    /// have guests bootstrap newly opened workspace files, extract local
    /// edits into ops BEFORE applying inbound ones (the echo-storm
    /// invariant), then resolve inbound events against the open buffers.
    pub(super) fn poll_collab(&mut self) -> bool {
        if self.collab.session.is_none() && self.collab.config.is_none() {
            return false;
        }
        self.poll_collab_active()
    }

    #[cold]
    #[inline(never)]
    fn poll_collab_active(&mut self) -> bool {
        use crate::collab::{CollabChannel, CollabEvent, CollabRole, CollabSession};
        if self.collab.session.is_none() {
            let Some((socket, role)) = self.collab.config.clone() else {
                return false;
            };
            // While the link is down there is no doc to converge panes of a
            // shared file through, yet input still reaches the active pane:
            // mirror it onto its siblings so panes cannot diverge
            // independently — the reconnect bootstrap keeps and replays
            // exactly ONE divergent text per file, and a second divergent
            // pane would be silently replaced by the attach pass.
            let mirrored = self.mirror_offline_siblings();
            if role == CollabRole::Guest {
                match crate::collab::solo_relay_ready() {
                    Ok(true) => {}
                    Ok(false) => return mirrored,
                    Err(e) => {
                        self.status = format!("Could not start the collaboration relay: {e}");
                        return true;
                    }
                }
            }
            let due = self
                .collab
                .last_connect
                .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(2));
            if !due {
                return mirrored;
            }
            self.collab.last_connect = Some(std::time::Instant::now());
            match CollabChannel::connect(&socket, role) {
                Some(ch) => {
                    let mut session = CollabSession::new(ch, collab_display_name());
                    if session.role == CollabRole::Guest {
                        session.send_notes_request();
                    }
                    self.collab.session = Some(session);
                }
                None => return mirrored,
            }
        }
        let mut session = self.collab.session.take().expect("connected above");
        let root = self.tree.root.clone();
        let mut changed = false;

        // Guests share every text file they open under the workspace; files
        // not open on a peer are ignored until opened, then bootstrapped.
        if session.role == CollabRole::Guest {
            let mut files: Vec<String> = Vec::new();
            let mut collect = |editors: &[crate::widgets::editor::Editor]| {
                for ed in editors {
                    if ed.has_non_text_view() {
                        continue;
                    }
                    if let Some(file) = ed.path.as_ref().and_then(|p| collab_file_key(&root, p)) {
                        files.push(file);
                    }
                }
            };
            for group in self.editor_layout.all_groups(&self.editor) {
                collect(&group.editors);
            }
            for file in files {
                if !session.is_live(&file) && !session.is_bootstrapping(&file) {
                    session.request_file(&file);
                    changed = true;
                }
            }
        }

        // Invariant 1a: extract-before-apply. Applying remote ops first
        // would re-diff them below as local edits and rebroadcast (echo).
        // Only ATTACHED buffers extract (collab_doc_gen != 0): a buffer
        // created after its file went live — a split duplicate, a reopen —
        // was loaded from the disk copy, which is stale by construction
        // (guests never write shared files). Diffing it against the doc
        // would broadcast a delete-everything/reinsert-the-old-file op set
        // and revert every peer; the attach pass below seeds it instead.
        let is_owner = !self.is_collab_guest();
        let mut extract = |editors: &mut [crate::widgets::editor::Editor]| {
            for ed in editors.iter_mut() {
                if ed.has_non_text_view() {
                    continue;
                }
                let Some(file) = ed.path.as_ref().and_then(|p| collab_file_key(&root, p)) else {
                    continue;
                };
                if ed.collab_doc_gen == 0 || !session.is_live(&file) {
                    continue;
                }
                if ed.edit_seq == ed.collab_synced_seq {
                    continue;
                }
                if is_owner {
                    session.set_doc_final_newline(&file, ed.has_final_newline());
                }
                session.local_change(&file, &ed.lines.join("\n"));
                ed.collab_synced_seq = ed.edit_seq;
                ed.collab_doc_gen = session.doc_gen(&file).unwrap_or(0);
            }
        };
        for group in self.editor_layout.all_groups_mut(&mut self.editor) {
            extract(&mut group.editors);
        }

        // Invariant 1b: drain and resolve. The owner-side lookup opens the
        // requested file as a background tab when needed, so guest edits
        // land in a real buffer that saves, auto-saves, and reloads through
        // the one code path.
        let events = session.poll_with_meta(|file| self.owner_buffer_doc(&root, file));
        for event in events {
            changed = true;
            match event {
                CollabEvent::RemoteEdit { file, site, spans } => {
                    let doc_gen = session.doc_gen(&file).unwrap_or(0);
                    // An AI stream's fragments span many ticks; the whole
                    // stream is one undo step, as its cancel already is, so
                    // the driver can still reject it (#1207). Any other
                    // peer's edit opens none (#919).
                    let group = self
                        .collab
                        .stream
                        .as_ref()
                        .filter(|st| st.file == file && st.site == site)
                        .map(|st| st.undo_group);
                    self.apply_collab_spans(&root, &file, &spans, doc_gen, group);
                }
                CollabEvent::Bootstrapped { file, text } => {
                    let doc_gen = session.doc_gen(&file).unwrap_or(0);
                    let owner_text = text.clone();
                    let base = self.collab.offline_base.remove(&file);
                    if let Some(kept) = self.finish_collab_bootstrap(&root, &file, text, doc_gen) {
                        // A buffer diverged while the link was down: replay
                        // the divergence as local edits so the offline work
                        // reaches every peer; the attach pass below re-seeds
                        // the kept panes from the doc once it holds the
                        // replayed text. With a harvested base, only this
                        // side's offline delta replays (three-way against
                        // the owner's snapshot), so owner edits made during
                        // the outage survive.
                        let replay = match base {
                            Some(base) => {
                                crate::collab::merge_offline_texts(&base, &kept, &owner_text)
                            }
                            None => kept,
                        };
                        session.local_change(&file, &replay);
                    }
                }
                CollabEvent::BootstrapTimedOut { file } => {
                    self.status = format!("{file}: no session owner answered; editing locally");
                }
                CollabEvent::OwnerLeft => {
                    self.status = String::from("The session owner left; saves now write to disk");
                }
                CollabEvent::OwnerReturned { files } => {
                    // The new owner starts from the file on disk, so that is
                    // the merge base for this guest's work since the owner
                    // left (#1147): only this side's changes replay, and any
                    // the new owner already made survive.
                    for file in files {
                        match crate::collab::contained_path(&root, &file)
                            .and_then(|p| std::fs::read_to_string(p).ok())
                        {
                            Some(disk) => {
                                self.collab
                                    .offline_base
                                    .insert(file, disk.replace("\r\n", "\n"));
                            }
                            None => {
                                self.collab.offline_base.remove(&file);
                            }
                        }
                    }
                    self.status = String::from("The session owner is back; rejoining shared files");
                }
                CollabEvent::Caret {
                    file,
                    site,
                    row,
                    col,
                    name,
                } => {
                    // Truncate at ingest so a peer's name can never paint a
                    // whole row; refresh the fade clock only on real moves
                    // (a re-broadcast of a parked caret keeps its old tag
                    // age, or the tag would never fade).
                    let name: String = name.chars().take(24).collect();
                    let moved = self.collab.carets.get(&site).is_none_or(|c| {
                        c.file != file || c.row != row || c.col != col || c.name != name
                    });
                    if moved {
                        self.collab.carets.insert(
                            site,
                            CollabCaret {
                                file,
                                row,
                                col,
                                name,
                                last_moved: std::time::Instant::now(),
                            },
                        );
                    }
                }
                CollabEvent::StreamState {
                    file,
                    site,
                    name,
                    active,
                } => {
                    // Truncate like caret names: a badge can never paint a
                    // whole status row.
                    let name: String = name.chars().take(24).collect();
                    let same = |st: &CollabStreamInfo| st.file == file && st.site == site;
                    let previous = self.collab.stream.take();
                    let undo_group = match &previous {
                        Some(st) if active && same(st) => st.undo_group,
                        _ => next_remote_undo_group(),
                    };
                    // A stream that ended (or gave way to another) closes
                    // its undo step; one whose cancel restored the text
                    // leaves none.
                    if let Some(st) = previous.filter(|st| !(active && same(st))) {
                        self.end_collab_undo_group(&root, &st.file, st.undo_group);
                    }
                    self.collab.stream = active.then_some(CollabStreamInfo {
                        file,
                        name,
                        site,
                        undo_group,
                    });
                }
                // The cancel request is for the streaming pilot, not for
                // viewers; the badge clears via StreamState(inactive).
                CollabEvent::StreamCancel => {}
                CollabEvent::Note(note) => {
                    if self.notes.merge(note) {
                        self.save_notes(Some(&session));
                    }
                }
                CollabEvent::NotesRequested => {
                    for note in self.notes.all().to_vec() {
                        session.send_note(&note);
                    }
                }
                CollabEvent::Renamed { from, to } => {
                    self.rekey_collab_ui_state(&from, &to);
                    if let (Some(old_path), Some(new_path)) = (
                        crate::collab::contained_path(&root, &from),
                        crate::collab::contained_path(&root, &to),
                    ) {
                        let had_open_tab = self.editor_layout.all_groups(&self.editor).any(|g| {
                            g.editors.iter().any(|e| {
                                e.path
                                    .as_deref()
                                    .is_some_and(|p| p.strip_prefix(&old_path).is_ok())
                            })
                        });
                        self.rename_open_path_everywhere(&old_path, &new_path);
                        self.rename_review_boxes_path(&old_path, &new_path);
                        self.sync_open_file_poll_mtime();
                        for dir in [old_path.parent(), new_path.parent()].into_iter().flatten() {
                            if let Some(idx) = self.tree.index_of_dir(dir) {
                                self.tree.refresh_children(idx);
                            }
                        }
                        if let Some(lsp) = self.lsp.manager.as_mut() {
                            let is_dir = new_path.is_dir();
                            lsp.did_rename_files(vec![crate::lsp::manager::FileRenameOp {
                                old: old_path,
                                new: new_path,
                                is_dir,
                            }]);
                        }
                        if had_open_tab {
                            self.status = format!("Shared file renamed: {from} \u{2192} {to}");
                        }
                    }
                }
                CollabEvent::DocMeta {
                    file,
                    final_newline,
                } => {
                    if let Some(path) = crate::collab::contained_path(&root, &file) {
                        for ed in self
                            .editor_layout
                            .all_groups_mut(&mut self.editor)
                            .flat_map(|g| g.editors.iter_mut())
                        {
                            if !ed.has_non_text_view() && ed.path.as_deref() == Some(path.as_path())
                            {
                                let was_synced = ed.edit_seq == ed.collab_synced_seq;
                                ed.set_final_newline(final_newline);
                                if was_synced {
                                    // Echo suppression: `set_final_newline` bumps
                                    // `edit_seq` (and `last_edit_at`) for delayed
                                    // autosave; keep `collab_synced_seq` aligned
                                    // when no unextracted local edit was pending.
                                    ed.collab_synced_seq = ed.edit_seq;
                                }
                                changed = true;
                            }
                        }
                    }
                }
            }
        }

        // Attach-and-mirror: a buffer of a live file that has never synced
        // (gen 0: a fresh split duplicate or reopen holding stale disk
        // text) is seeded from the replicated text, and a clean buffer
        // whose generation fell behind (a sibling pane extracted a local
        // edit) mirrors the doc. Every pane of a live file converges every
        // tick — "the first found stays synced" was unstable, because
        // focusing another group reorders which pane is found first, and a
        // behind pane accepting a keystroke would diff its older text
        // against the doc and silently delete the other pane's work.
        let mut attach = |editors: &mut [crate::widgets::editor::Editor]| {
            for ed in editors.iter_mut() {
                // Diff/image/sheet tabs can carry a shared file's path, but
                // their `lines` are not documents: never seed or mark them.
                if ed.has_non_text_view() {
                    continue;
                }
                let Some(file) = ed.path.as_ref().and_then(|p| collab_file_key(&root, p)) else {
                    continue;
                };
                let Some(doc_gen) = session.doc_gen(&file) else {
                    continue;
                };
                if ed.collab_doc_gen == 0
                    && is_owner
                    && session.known_doc_final_newline(&file).is_none()
                {
                    session.set_doc_final_newline(&file, ed.has_final_newline());
                }
                let doc_fnl = session.known_doc_final_newline(&file);
                let meta_differs = doc_fnl.is_some_and(|fnl| ed.has_final_newline() != fnl);
                if (ed.collab_doc_gen == doc_gen && !meta_differs)
                    || (ed.collab_doc_gen != 0 && ed.edit_seq != ed.collab_synced_seq)
                {
                    continue;
                }
                let text = session
                    .doc_text(&file)
                    .expect("doc_gen implies a live doc")
                    .to_string();
                // The owner's buffer at snapshot creation already IS the
                // doc text: attach without a cursor-jolting replace.
                if ed.lines.join("\n") != text {
                    ed.replace_all_lines(text.split('\n').map(str::to_string).collect());
                    changed = true;
                }
                if let Some(doc_fnl) = doc_fnl
                    && ed.has_final_newline() != doc_fnl
                {
                    ed.set_final_newline(doc_fnl);
                    changed = true;
                }
                ed.collab_synced_seq = ed.edit_seq;
                ed.collab_doc_gen = doc_gen;
            }
        };
        for group in self.editor_layout.all_groups_mut(&mut self.editor) {
            attach(&mut group.editors);
        }

        // Broadcast this participant's caret when it moved in a live file.
        if let Some(file) = self
            .editor
            .path
            .as_ref()
            .and_then(|p| collab_file_key(&root, p))
            && session.is_live(&file)
        {
            let caret = (file, self.editor.cursor_row, self.editor.cursor_col);
            if self.collab.caret_sent.as_ref() != Some(&caret) {
                session.send_caret(&caret.0, caret.1, caret.2);
                self.collab.caret_sent = Some(caret);
            }
        }

        if session.disconnected() {
            self.drop_lost_collab_session(session);
            return true;
        }
        self.collab.session = Some(session);
        changed | self.collab_labels_dirty()
    }

    /// Re-key local collab UI state (peer carets, stream badge, sent caret,
    /// offline merge bases) when a workspace path moves `from -> to` (#1382).
    pub(super) fn rekey_collab_ui_state(&mut self, from: &str, to: &str) {
        use crate::collab::rekey_path;
        for caret in self.collab.carets.values_mut() {
            if let Some(next) = rekey_path(&caret.file, from, to) {
                caret.file = next;
            }
        }
        if let Some(st) = self.collab.stream.as_mut()
            && let Some(next) = rekey_path(&st.file, from, to)
        {
            st.file = next;
        }
        if let Some((file, _, _)) = self.collab.caret_sent.as_mut()
            && let Some(next) = rekey_path(file, from, to)
        {
            *file = next;
        }
        let moved_bases: Vec<(String, String)> = self
            .collab
            .offline_base
            .keys()
            .filter_map(|k| rekey_path(k, from, to).map(|next| (k.clone(), next)))
            .collect();
        for (old_k, new_k) in moved_bases {
            if let Some(base) = self.collab.offline_base.remove(&old_k) {
                self.collab.offline_base.insert(new_k, base);
            }
        }
    }

    /// The relay hung up (EOF or a failed write): keeping the dead session
    /// made `is_live` lie forever while every op vanished. Drop it; the
    /// connect path re-attaches (2s backoff) and guest files re-bootstrap
    /// through the normal request path.
    pub(super) fn drop_lost_collab_session(&mut self, session: crate::collab::CollabSession) {
        // Harvest each live doc's replicated text first: it is the merge
        // base for offline edits at the next bootstrap. Without it, the
        // whole diverged buffer replays and reads the owner's concurrent
        // (unseen) edits as deletions.
        for (file, text) in session.live_texts() {
            self.collab.offline_base.insert(file, text);
        }
        self.status = String::from("Shared session link lost; reconnecting");
    }

    /// One redraw when the set of visible caret name tags changes with no
    /// accompanying wire traffic — i.e. the last tag crossing its 2s fade
    /// window (appearances already redraw via the Caret event itself).
    pub(super) fn collab_labels_dirty(&mut self) -> bool {
        let now = std::time::Instant::now();
        let any = self
            .collab
            .carets
            .values()
            .any(|c| now.duration_since(c.last_moved) < CARET_LABEL_FADE);
        let flipped = any != self.collab.labels_visible;
        self.collab.labels_visible = any;
        flipped
    }

    /// Cancel the AI stream (gutter stop button, Cmd+K X, palette): ask the
    /// streaming pilot over the relay to stop and revert. The badge clears
    /// when the pilot broadcasts StreamState(inactive), not optimistically —
    /// the revert is the pilot's to confirm.
    pub fn collab_cancel_stream(&mut self) {
        let Some(stream) = &self.collab.stream else {
            self.status = "No AI stream is active".into();
            return;
        };
        let Some(session) = &mut self.collab.session else {
            self.status = "No AI stream is active".into();
            return;
        };
        session.send_stream_cancel();
        self.status = format!("Asked {} to stop streaming", stream.name);
    }

    /// The buffer row wearing the gutter stop button: the pilot's ghost
    /// caret row when the streamed file is active here (the button rides
    /// the stream), else the top visible row so the button is always in
    /// view; None when no stream targets the active file.
    pub(super) fn stream_stop_row(&self) -> Option<usize> {
        let stream = self.collab.stream.as_ref()?;
        let active = self
            .editor
            .path
            .as_ref()
            .and_then(|p| collab_file_key(&self.tree.root, p))?;
        if active != stream.file {
            return None;
        }
        Some(
            self.collab
                .carets
                .get(&stream.site)
                .filter(|c| c.file == stream.file)
                .map(|c| c.row)
                .unwrap_or(self.editor.scroll),
        )
    }

    /// While the collab link is down, mirror the active pane onto its
    /// sibling panes of the same file (nothing else converges them without
    /// a live doc). Input only reaches the active pane, so running this
    /// every tick keeps all panes equal and the reconnect bootstrap sees
    /// exactly one divergent text per file. Only a previously-attached pane
    /// (generation != 0) mirrors out: a fresh reopen's disk text is stale
    /// by construction and would revert siblings still holding session
    /// text.
    pub(super) fn mirror_offline_siblings(&mut self) -> bool {
        if self.editor.collab_doc_gen == 0 || self.editor.has_non_text_view() {
            return false;
        }
        let Some(path) = self.editor.path.clone() else {
            return false;
        };
        if collab_file_key(&self.tree.root, &path).is_none() {
            return false;
        }
        let lines = self.editor.lines.clone();
        let mut changed = false;
        let mut mirror = |ed: &mut crate::widgets::editor::Editor| {
            if ed.has_non_text_view() {
                return;
            }
            if ed.path.as_deref() != Some(path.as_path()) || ed.lines == lines {
                return;
            }
            ed.replace_all_lines(lines.clone());
            changed = true;
        };
        let active = self.editor.active_index();
        for (i, ed) in self.editor.editors.iter_mut().enumerate() {
            if i != active {
                mirror(ed);
            }
        }
        for group in self.editor_layout.inactive_groups_mut() {
            for ed in group.editors.iter_mut() {
                mirror(ed);
            }
        }
        changed
    }

    /// The owner's current text for a file a guest asked to share: the open
    /// buffer if any, else open it as a background tab (keeping the owner's
    /// focus where it was) and read that. None declines the request
    /// (missing, unreadable, or not a text buffer).
    #[cfg(test)]
    pub(super) fn owner_buffer_text(&mut self, root: &Path, file: &str) -> Option<String> {
        self.owner_buffer_doc(root, file).map(|(text, _)| text)
    }

    pub(super) fn owner_buffer_doc(&mut self, root: &Path, file: &str) -> Option<(String, bool)> {
        let path = crate::collab::contained_path(root, file)?;
        // First TEXT tab with the path: a diff tab of the same file found
        // first must not make the owner decline a share its real buffer
        // could serve.
        let is_text = |ed: &&crate::widgets::editor::Editor| {
            ed.path.as_deref() == Some(path.as_path())
                && ed.diff.is_none()
                && ed.image.is_none()
                && ed.sheet.is_none()
        };
        if let Some(ed) = self
            .editor_layout
            .all_groups(&self.editor)
            .flat_map(|g| g.editors.iter())
            .find(is_text)
        {
            return Some((ed.lines.join("\n"), ed.has_final_newline()));
        }
        if !path.is_file() {
            return None;
        }
        let keep = self.editor.active_index();
        self.editor.open_in_new_tab(&path).ok()?;
        let opened = self.editor.active_index();
        self.editor.select(keep);
        let ed = &self.editor.editors[opened];
        (ed.diff.is_none() && ed.image.is_none() && ed.sheet.is_none())
            .then(|| (ed.lines.join("\n"), ed.has_final_newline()))
    }

    /// Close a remote undo group in every text tab of `file` (#1207).
    pub(super) fn end_collab_undo_group(&mut self, root: &Path, file: &str, group: u64) {
        let Some(path) = crate::collab::contained_path(root, file) else {
            return;
        };
        for ed in self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|g| g.editors.iter_mut())
        {
            if ed.path.as_deref() == Some(path.as_path()) && !ed.has_non_text_view() {
                ed.end_remote_undo_group(group);
            }
        }
    }

    /// Replay resolved remote spans onto every open buffer for `file`,
    /// converting each byte span to the editor's char coordinates. Spans are
    /// sequential (each relative to the text with earlier ones applied), so
    /// they apply one at a time: an AI stream's all in `undo_group`'s one
    /// undo step (#1207), a peer's (no group) in no step of their own but
    /// carried into the undo history (#919). Every ATTACHED pane
    /// gets them (attached panes hold identical text, so the byte offsets
    /// are valid in each); a never-attached pane still holds stale disk
    /// text where the offsets would splice garbage — the attach pass seeds
    /// it from the doc instead.
    pub(super) fn apply_collab_spans(
        &mut self,
        root: &Path,
        file: &str,
        spans: &[crate::collab::ResolvedSpan],
        doc_gen: u64,
        undo_group: Option<u64>,
    ) {
        let Some(path) = crate::collab::contained_path(root, file) else {
            return;
        };
        // Every matching TEXT tab, not the first tab found by path: a
        // diff/image/sheet tab carries the path too (close-by-path), and a
        // first-found lookup let one shadow the real text tab out of its
        // updates while the spans spliced into a buffer that is not a
        // document.
        let apply = |ed: &mut crate::widgets::editor::Editor| {
            if ed.has_non_text_view() {
                return;
            }
            if ed.collab_doc_gen == 0 {
                return;
            }
            for s in spans {
                let edit = crate::widgets::editor::TextSpanEdit {
                    start: crate::collab::position(&ed.lines, s.at),
                    end: crate::collab::position(&ed.lines, s.at + s.deleted),
                    new_text: s.inserted.clone(),
                    utf16: false,
                };
                match undo_group {
                    Some(group) => ed.apply_remote_span_edits(&[edit], group),
                    None => ed.apply_peer_span_edit(&edit),
                };
            }
            // Echo suppression: apply_span_edits bumped edit_seq, which would
            // re-arm the tick diff and rebroadcast what was just applied.
            ed.collab_synced_seq = ed.edit_seq;
            ed.collab_doc_gen = doc_gen;
        };
        for ed in self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|g| g.editors.iter_mut())
        {
            if ed.path.as_deref() == Some(path.as_path()) {
                apply(ed);
            }
        }
    }

    /// A guest's bootstrap snapshot landed: swap every open buffer for the
    /// file to the owner's canonical text (usually identical to what was
    /// read from disk) and mark them synced, which also lifts the input
    /// gate. A buffer that was already attached to an earlier session
    /// incarnation and diverges from the snapshot holds work made while the
    /// link was down — work that exists nowhere else, so replacing it would
    /// silently delete it. Such a buffer keeps its text and is returned for
    /// the caller to re-inject as local edits (panes converged every tick
    /// before the link died, so any divergent pane carries the same text).
    pub(super) fn finish_collab_bootstrap(
        &mut self,
        root: &Path,
        file: &str,
        text: String,
        doc_gen: u64,
    ) -> Option<String> {
        let path = crate::collab::contained_path(root, file)?;
        let lines: Vec<String> = text.split('\n').map(str::to_string).collect();
        let mut kept = None;
        let mut finish = |ed: &mut crate::widgets::editor::Editor| {
            if ed.has_non_text_view() {
                return;
            }
            if ed.collab_doc_gen != 0 && ed.lines != lines {
                // Offline divergence: keep the buffer; gen 0 lets the
                // attach pass re-mark it once the doc holds the merged
                // text (the caller's local_change makes them equal).
                if kept.is_none() {
                    kept = Some(ed.lines.join("\n"));
                }
                ed.collab_doc_gen = 0;
                return;
            }
            if ed.lines != lines {
                ed.replace_notebook_backing_lines(lines.clone());
            }
            ed.collab_synced_seq = ed.edit_seq;
            ed.collab_doc_gen = doc_gen;
        };
        // Every matching TEXT tab (see apply_collab_spans): first-found let
        // a diff tab of the file swallow the snapshot while the text tab
        // went unmarked.
        for ed in self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|g| g.editors.iter_mut())
        {
            if ed.path.as_deref() == Some(path.as_path()) {
                finish(ed);
            }
        }
        self.status = format!("{file} is now live-shared");
        kept
    }

    /// True when this croft is a solo-viewport guest: the session owner is
    /// the one writer of shared files to disk, so every save/reload/replace
    /// path for workspace files is gated here. Config-based (not
    /// connection-based) so the gates hold while the relay is still coming
    /// up.
    pub(super) fn is_collab_guest(&self) -> bool {
        matches!(
            self.collab.config,
            Some((_, crate::collab::CollabRole::Guest))
        )
    }
}

impl App {
    /// Ask for a new lane's name (#348); the palette command and `Cmd+K
    /// Shift+L` both land here.
    pub(super) fn open_new_lane_prompt(&mut self) {
        self.open_input_prompt(crate::widgets::input_prompt::InputPrompt::new(
            crate::widgets::input_prompt::InputPurpose::NewWorktreeLane,
            String::from("New worktree lane"),
            String::from("what the agent will work on"),
        ));
    }

    /// Create a worktree lane and add it as a workspace root (#348).
    ///
    /// The worktree is a SIBLING of the repo, never a child: a worktree
    /// nested inside its own repo is a working tree git then tries to track,
    /// and the Explorer would show the lane inside the root it was cut from.
    pub(super) fn create_worktree_lane(&mut self, name: &str) {
        let repo = self.workspace_root().to_path_buf();
        let Some(mut lane) = crate::git::WorktreeLane::plan(&repo, name) else {
            // Refused rather than defaulted: a name with nothing usable in
            // it would otherwise become the branch `agent/`.
            self.status = format!("{name:?} has no letters or digits to name a lane after");
            return;
        };
        if lane.path.exists() {
            self.status = format!("{} already exists — pick another name", lane.path.display());
            return;
        }
        match crate::git::add_worktree_lane(&repo, &mut lane) {
            Ok(()) => {
                // The pane needs only the folder git just made. Were it to
                // wait for the Explorer's section, a cancelled or replaced
                // load would leave a lane that never opens and whose name
                // is taken. Only its agent waits, so that the review queue
                // sees the first file it writes.
                self.open_lane_pane(&lane);
                let opened = self.status.clone();
                self.load_workspace(
                    workspace_load::Request::Add(lane.path.clone()),
                    true,
                    Some(Box::new(move |app| app.status = opened)),
                );
            }
            Err(why) => self.status = format!("Could not create the lane: {why}"),
        }
    }

    /// The pane half of a new lane (#348): a named terminal in the worktree,
    /// running the configured agent's launch line when there is one. The
    /// status says which of the three outcomes happened — agent started,
    /// plain shell because no agent is configured, or plain shell because
    /// the configured agent has no launch line — since a lane that quietly
    /// opens a shell where the user expected an agent reads as broken.
    pub(super) fn open_lane_pane(&mut self, lane: &crate::git::WorktreeLane) {
        let slug = lane
            .branch
            .strip_prefix("agent/")
            .unwrap_or(&lane.branch)
            .to_string();
        let agent = self
            .lane_agent
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(str::to_ascii_lowercase);
        let launch = agent
            .as_deref()
            .and_then(|a| self.agents.launch_line(a))
            .map(str::to_string);
        let mut term = match PtyTerminal::new(&lane.path) {
            Ok(t) => t,
            Err(e) => {
                self.status = format!(
                    "Lane {} on branch {} — could not open its pane: {e}",
                    lane.path.display(),
                    lane.branch
                );
                return;
            }
        };
        term.set_manual_name(Some(format!("Lane: {slug}")));
        if let Some(cmd) = &launch {
            self.lane_launches.push(LaneLaunch {
                lane: lane.path.clone(),
                pane: term.uid(),
                command: cmd.clone(),
            });
        }
        let seated = launch.is_some();
        // Recorded BEFORE the insert: `insert_terminal` saves the terminal
        // session, and the save reads this map.
        self.lane_panes.insert(
            term.uid(),
            crate::terminal_session::LaneRecord {
                // Canonical, like the workspace roots it is compared with
                // when the lane closes; taken now, while the directory
                // exists to resolve.
                path: lane
                    .path
                    .canonicalize()
                    .unwrap_or_else(|_| lane.path.clone())
                    .display()
                    .to_string(),
                branch: lane.branch.clone(),
                agent: if seated { agent.clone() } else { None },
                base: lane.base.clone(),
                launch_owed: false,
            },
        );
        self.insert_terminal(term);
        let pane = match (agent, seated) {
            (Some(a), true) => format!("{a} started in pane Lane: {slug}"),
            (Some(a), false) => {
                format!(
                    "plain shell in pane Lane: {slug} (agents.json has no launch line for {a:?})"
                )
            }
            (None, _) => format!("shell in pane Lane: {slug} (set lane_agent to start an agent)"),
        };
        self.status = format!(
            "Lane {} on branch {} — {pane}",
            lane.path.display(),
            lane.branch
        );
    }

    /// Start the agents of new and restored lanes that are workspace roots by
    /// now, each in a pane nobody has typed into. One whose folder did not
    /// come, or whose pane went on to something else, is left to the user:
    /// the review queue would miss its writes, or it would run in the wrong
    /// place.
    pub(super) fn start_lane_agents(&mut self) {
        if self.lane_launches.is_empty() {
            return;
        }
        let waiting = self.lane_launches.len();
        for launch in std::mem::take(&mut self.lane_launches) {
            if self
                .workspace_load
                .as_ref()
                .is_some_and(|load| load.may_open(&launch.lane))
            {
                self.lane_launches.push(launch);
                continue;
            }
            let Some(term) = self.terminals.iter_mut().find(|t| t.uid() == launch.pane) else {
                continue;
            };
            let open = self.lane_panes.get(&launch.pane).is_some_and(|lane| {
                self.roots
                    .iter()
                    .any(|root| root.as_os_str() == lane.path.as_str())
            });
            let why = if !open {
                "its folder is not in the workspace"
            } else if term.has_had_input() {
                "its pane was used meanwhile"
            } else {
                term.write_input(lane_launch_input(&launch.command).as_bytes());
                continue;
            };
            let note = format!("the lane's agent was not started: {why}");
            crate::output::push(
                "Agents",
                crate::output::OutputLevel::Warn,
                &format!(
                    "{}: {note}. Its launch line: {}",
                    launch.lane.display(),
                    launch.command
                ),
            );
            self.status = if open {
                format!("Lane {}: {note}", launch.lane.display())
            } else {
                format!("{} ({note})", self.status)
            };
        }
        if self.lane_launches.len() < waiting {
            self.save_terminal_session_if_hosted();
        }
    }

    /// The review-queue summary, one row per agent, grouped by the workspace
    /// root each file lives under (#348).
    ///
    /// Grouping is what makes the queue usable once worktree lanes exist:
    /// with an agent working in a lane and you working in the main checkout,
    /// a flat list of basenames cannot say which `mod.rs` it means. Each
    /// group is named by its lane's BRANCH where the root is a lane, and by
    /// the root's display label otherwise.
    ///
    /// A row whose files all sit under ONE root keeps the pre-grouping flat
    /// shape, `agent: n to review (a.rs, b.rs)`: with one group the label
    /// names the only place the files could be and the group count merely
    /// repeats `n`. So the common single-root session is untouched, and
    /// grouping appears exactly when there is something to tell apart.
    ///
    /// A grouped row carries labels and counts but no file names, because
    /// the status bar is one row that elides its MIDDLE: a row long enough
    /// to be cut loses the group labels, which is precisely what grouping
    /// exists to show. The flat row keeps its sample, being short already.
    pub(super) fn agent_lane_rows(&self) -> Vec<String> {
        let roots: Vec<PathBuf> = self.roots.iter().map(Path::to_path_buf).collect();
        let labels = crate::workspace::root_display_labels(&roots);
        // A lane's branch names it better than its directory does: the
        // directory is `repo-fix-login`, the branch is what the agent is on.
        let branch_of = |root: &Path| -> Option<String> {
            self.lane_panes
                .values()
                .find(|l| Path::new(&l.path) == root)
                .map(|l| l.branch.clone())
        };
        // Up to three names per group, with an ellipsis when there are more:
        // a count next to a truncated list otherwise reads as an
        // enumeration that lost two entries.
        let sample = |files: &[&crate::agent_lane::LaneFile]| -> String {
            let names: Vec<String> = files
                .iter()
                .take(3)
                .map(|f| {
                    let name = f
                        .path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if f.shared {
                        format!("{name} (shared)")
                    } else {
                        name
                    }
                })
                .collect();
            let mut out = names.join(", ");
            if files.len() > names.len() {
                out.push_str(", \u{2026}");
            }
            out
        };
        self.agent_ledger
            .agents()
            .into_iter()
            .map(|agent| {
                let n = self.agent_ledger.unreviewed_count(agent);
                let groups = self.agent_ledger.lane_by_root(agent, &roots);
                // One group is the single-root session this feature does not
                // change: the root label would name the only place the files
                // could be, and the group count would repeat `n`.
                if groups.len() <= 1 {
                    let files = groups.first().map(|(_, f)| sample(f)).unwrap_or_default();
                    return format!("{agent}: {n} to review ({files})");
                }
                // A lane's branch is derived from its slug alone, so two
                // lanes cut from different repos can share one; fall back to
                // the disambiguated root label when that happens, since a
                // row naming two groups identically is worse than a row
                // naming them by folder.
                let branches: Vec<Option<String>> = groups
                    .iter()
                    .map(|(root, _)| root.and_then(&branch_of))
                    .collect();
                let named: Vec<String> = groups
                    .iter()
                    .zip(&branches)
                    .map(|((root, files), branch)| {
                        let root_label = |r: &Path| {
                            roots
                                .iter()
                                .position(|candidate| candidate == r)
                                .and_then(|i| labels.get(i).cloned())
                                .unwrap_or_else(|| r.display().to_string())
                        };
                        let label = match (root, branch) {
                            (Some(_), Some(b))
                                if branches.iter().flatten().filter(|o| *o == b).count() == 1 =>
                            {
                                b.clone()
                            }
                            (Some(r), _) => root_label(r),
                            (None, _) => String::from("outside the workspace"),
                        };
                        // Labels and counts only. The status bar is ONE row
                        // and elides the MIDDLE of anything too long
                        // (`elide_middle`), so a row carrying samples for
                        // every group loses the group labels first — the
                        // one thing grouping adds. Which files they are is
                        // a question the Explorer's dots already answer.
                        format!("{label} {}", files.len())
                    })
                    .collect();
                format!("{agent}: {n} to review \u{2014} {}", named.join("; "))
            })
            .collect()
    }

    /// Give each lane's root row in the Explorer its branch and its agent
    /// (#348), from the lane panes: `agent/fix-login · ◆ claude ●` while the
    /// agent is seated, the configured agent's name before it is, the branch
    /// alone for a plain-shell lane. Runs from the top of `render`; the map
    /// is swapped only when its contents change, so the common frame costs a
    /// walk over a handful of lanes and a small map that is then dropped.
    pub(super) fn sync_lane_root_badges(&mut self) {
        // Several panes on one lane: the pane that knows the most decides
        // the badge, whichever order the map walks them in. Seated beats
        // configured beats plain, decided from the state rather than by
        // reading the glyph back out of the text.
        let mut best: std::collections::HashMap<PathBuf, (u8, String)> =
            std::collections::HashMap::new();
        for (uid, lane) in &self.lane_panes {
            let seated = self
                .terminals
                .iter()
                .find(|t| t.uid() == *uid)
                .and_then(|t| t.agent());
            let rank = match (seated, lane.agent.as_deref()) {
                (Some(_), _) => 2,
                (None, Some(_)) => 1,
                (None, None) => 0,
            };
            let key = PathBuf::from(&lane.path);
            if best.get(&key).is_some_and(|(have, _)| *have >= rank) {
                continue;
            }
            let badge = lane_root_badge(&lane.branch, seated, lane.agent.as_deref());
            best.insert(key, (rank, badge));
        }
        let badges: std::collections::HashMap<PathBuf, String> =
            best.into_iter().map(|(k, (_, b))| (k, b)).collect();
        // Swapped only on a change: the map built here is dropped, not
        // handed to the tree, when nothing moved.
        if *self.tree.root_badges != badges {
            self.tree.root_badges = std::sync::Arc::new(badges);
        }
    }

    /// Close the panes that belong to the lane at `lane` (#348), through the
    /// undoable close so a mistaken lane removal does not also lose the
    /// pane's scrollback. Returns how many closed and how many stayed.
    ///
    /// The close refuses the last pane, and a lane pane left standing would
    /// sit in a directory git just removed; so when the lane's panes are ALL
    /// the panes, a fresh shell in the primary root is opened first to be
    /// the one that stays. Only when that shell cannot spawn does a lane
    /// pane remain, stripped of its lane name, and the caller says so.
    pub(super) fn close_lane_panes(&mut self, lane: &Path) -> (usize, usize) {
        let doomed: Vec<usize> = self
            .terminals
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                self.lane_panes
                    .get(&t.uid())
                    .is_some_and(|l| Path::new(&l.path) == lane)
            })
            .map(|(i, _)| i)
            .collect();
        if !doomed.is_empty() && doomed.len() == self.terminals.len() {
            // Pushed, not `insert_terminal`ed: the doomed indices must stay
            // where they are, and the session is saved by the closes below.
            match PtyTerminal::new(self.roots.primary()) {
                Ok(term) => self.terminals.push(term),
                Err(e) => self.status = format!("Could not open a replacement pane: {e}"),
            }
        }
        let (mut closed, mut kept) = (0, 0);
        // Highest index first so the earlier indices stay valid.
        for idx in doomed.into_iter().rev() {
            let uid = self.terminals[idx].uid();
            if self.close_terminal_at(idx) {
                closed += 1;
            } else {
                // The last pane stays; it is no longer a lane's (its
                // worktree is gone), so it stops wearing the lane's name.
                kept += 1;
                self.terminals[idx].set_manual_name(None);
                self.lane_panes.remove(&uid);
            }
        }
        (closed, kept)
    }

    /// The first file under `dir` open with unsaved edits in any editor
    /// group, named relative to `dir`, for a removal to refuse on: git
    /// sees only what is on disk, and the tab's edits are not there yet.
    /// A sheet cell still being typed into is an unsaved edit too.
    pub(super) fn unsaved_file_under(&self, dir: &Path) -> Option<String> {
        self.editor_layout
            .all_groups(&self.editor)
            .flat_map(|g| g.editors.iter())
            .filter(|e| e.dirty || e.sheet_pending_cell().is_some())
            .find_map(|e| e.path.as_deref().filter(|p| p.starts_with(dir)))
            .map(|p| p.strip_prefix(dir).unwrap_or(p).display().to_string())
    }

    /// Point the COMMITS graph at `base..lane` for the active lane (#348).
    ///
    /// Uses `active_scm_root` like `close_worktree_lane` beside it, rather
    /// than the primary: a lane is never index 0, and a sibling command that
    /// silently switched which root it acted on is how that one destroyed a
    /// lane in testing.
    ///
    /// Leaves the panel showing the diff until something else refreshes it -
    /// the tag on the reply keeps a background history fetch from replacing
    /// it, and returning to history is the ordinary refresh path.
    pub(super) fn diff_worktree_lane(&mut self) {
        let lane = self.active_scm_root.clone();
        if lane == self.roots.primary() {
            self.status =
                String::from("The primary folder is not a lane — open a file in the lane first");
            return;
        }
        let Some(record) = self
            .lane_panes
            .values()
            .find(|r| std::path::Path::new(&r.path) == lane)
        else {
            self.status = String::from("No lane is open for this folder");
            return;
        };
        // A lane made before the base was recorded, or cut from a detached
        // HEAD, has nothing to diff against. Say which rather than showing an
        // empty graph that reads as "no commits".
        let Some(base) = record.base.clone() else {
            self.status = format!(
                "Lane {} records no base branch to diff against",
                record.branch
            );
            return;
        };
        let branch = record.branch.clone();
        self.graph_revspec = Some(format!("{base}..{branch}"));
        self.refresh_commit_graph();
        self.status = format!("COMMITS: {branch} against {base}");
    }

    /// Remove the active root's worktree lane, refusing when it is dirty
    /// (#348) or a tab in it has unsaved edits (#1050), and closing its
    /// panes and tabs.
    ///
    /// The refusal is the point. `git worktree remove` DISCARDS uncommitted
    /// work, so this is the one place in the lane flow where being wrong
    /// destroys something rather than annoying someone — and the check fails
    /// closed, treating a tree git cannot report on as unsafe.
    pub(super) fn close_worktree_lane(&mut self) {
        // The ACTIVE root, not the primary. `workspace_root()` is
        // `roots.primary()`, and a lane is appended by `add_workspace_folder`
        // so it is never index 0 — this targeted the user's main repo every
        // time. Today git's own "is a main working tree" refusal masks that,
        // but the guard is git's rather than ours: launch croft INSIDE a lane
        // (the workflow this feature creates) and the primary becomes a
        // removable worktree, so the directory is deleted, the folder cannot
        // be dropped, and the status reports success.
        let lane = self.active_scm_root.clone();
        if lane == self.roots.primary() {
            self.status =
                String::from("The primary folder is not a lane — open a file in the lane first");
            return;
        }
        // The diff outlives the lane otherwise: `remove_workspace_folder`
        // re-seeds the primary, and its COMMITS panel is then stuck on a
        // range whose right side no longer resolves.
        //
        // Cleared BEFORE the refusals, not in the success arm: `git worktree
        // remove` can still fail after `lane_removal_block` passed (a locked
        // worktree, below), and that arm returns too. On a refusal the rows
        // already drawn outlive the clear until the next refresh, which is
        // correct - they are still this lane's commits, and the lane is
        // still here.
        self.graph_revspec = None;
        // Unsaved tabs before git: git answers for the disk only, and once
        // the lane is gone such a tab's save recreates its folder as a
        // stray directory, off the lane's branch. First, too, because
        // saving one is what makes the tree dirty for the refusal below.
        if let Some(file) = self.unsaved_file_under(&lane) {
            self.status = format!(
                "Keeping the lane: {file} has unsaved changes \u{2014} save or revert first"
            );
            return;
        }
        if let Some(why) = crate::git::lane_removal_block(&lane) {
            self.status = format!("Keeping the lane: {why}");
            return;
        }
        // git FIRST, then the folder. `lane_removal_block` answers "is there
        // uncommitted work", which is not the same question as "will git
        // remove this" — a LOCKED worktree reports a clean status and is
        // then refused, measured. Dropping the folder first would leave the
        // user with the lane gone from their workspace and the directory
        // still on disk, which is the worst of both.
        match crate::git::remove_worktree_lane(&lane) {
            Ok(()) => {
                self.remove_workspace_folder(lane.clone());
                // `remove_workspace_folder` refuses the primary and says so
                // in the status; only claim success when the folder really
                // left, or a refusal there would be overwritten by a message
                // saying the whole thing worked.
                let (closed, kept) = self.close_lane_panes(&lane);
                // Its tabs go with its panes: every one is saved (the check
                // above), and each now shows a file that no longer exists.
                self.close_clean_tabs_under_everywhere(&lane);
                if self.roots.iter().any(|r| r == lane) {
                    self.status = format!(
                        "Removed {} on disk, but it is still in this workspace",
                        lane.display()
                    );
                } else if kept > 0 {
                    self.status = format!(
                        "Removed lane {} — its pane stays (no replacement pane could open) in a directory that is now gone",
                        lane.display()
                    );
                } else if closed > 0 {
                    self.status = format!(
                        "Removed lane {} and closed its pane (Cmd+K Shift+T reopens it)",
                        lane.display()
                    );
                } else {
                    self.status = format!("Removed lane {}", lane.display());
                }
            }
            Err(why) => self.status = format!("Keeping the lane: {why}"),
        }
    }

    /// Capture complete, unfiltered directory listings at the beginning of a
    /// working interval. A rename alone cannot distinguish a new file from
    /// an atomic replacement. When no reliable listing exists we decline to
    /// claim that the destination was absent.
    pub(super) fn snapshot_agent_directories(&mut self) {
        self.pre_agent_dirs = None;
        let Some(start) = self.agent_work_started() else {
            return;
        };
        let dirs: Vec<_> = self
            .tree
            .nodes
            .iter()
            .filter(|node| node.is_dir && node.expanded)
            .map(|node| node.path.clone())
            .collect();
        let snapshot = AgentDirectories::default();
        let result = snapshot.clone();
        let worker = std::thread::Builder::new()
            .name("agent-directory-names".into())
            .spawn(move || {
                let mut known = std::collections::HashMap::new();
                // Bound both the walk and the retained names. Only a complete
                // listing is evidence, including hidden and ignored entries.
                let mut budget = 32_768usize;
                for dir in dirs {
                    if budget == 0 || std::sync::Arc::strong_count(&result) == 1 {
                        break;
                    }
                    let Ok(dir) = dir.canonicalize() else {
                        continue;
                    };
                    let stamp = || std::fs::metadata(&dir).and_then(|m| m.modified()).ok();
                    let Some(before) = stamp().filter(|t| *t <= start) else {
                        continue;
                    };
                    let Ok(entries) = std::fs::read_dir(&dir) else {
                        continue;
                    };
                    let names = entries
                        .map(|entry| {
                            budget = budget.checked_sub(1)?;
                            Some(entry.ok()?.file_name())
                        })
                        .collect::<Option<std::collections::HashSet<_>>>();
                    if let Some(names) = names
                        && stamp() == Some(before)
                    {
                        known.insert(dir, names);
                    }
                }
                let _ = result.set(known);
            });
        if worker.is_ok() {
            self.pre_agent_dirs = Some(snapshot);
        }
    }

    /// Seat, re-judge, or unseat the agent in EVERY pane (#344), from the
    /// `(shell_pid, process_name)` samples the pill uses, and queue the
    /// transitions. Driven over panes rather than over samples: a pane whose
    /// foreground did not resolve this round (the agent exited and took the
    /// shell with it, a pid `sysinfo` missed) has no sample, and that must
    /// unseat it rather than leave the badge on forever. `quiet_after` is
    /// the working/quiet threshold ([`crate::agents::QUIET_AFTER`]; tests
    /// pass zero). Returns whether any pane's lane changed.
    pub(crate) fn apply_agent_samples(
        &mut self,
        samples: &[(i32, String)],
        quiet_after: std::time::Duration,
    ) -> bool {
        let previous_start = self.agent_work_started();
        let by_pid: std::collections::HashMap<i32, &str> = samples
            .iter()
            .map(|(pid, name)| (*pid, name.as_str()))
            .collect();
        let mut changed = false;
        for t in &mut self.terminals {
            let kind = t
                .shell_pid()
                .and_then(|pid| by_pid.get(&pid))
                .and_then(|name| self.agents.classify(name));
            let prev = t.agent().cloned();
            // Only the seated agent's own OSC 7501 reports judge it: not a
            // departed agent's, nor another program's.
            t.sample_reporter(
                prev.as_ref().map(|p| p.name.as_str()),
                kind.map(|k| k.name.as_str()),
            );
            let next = kind.map(|kind| crate::agents::AgentLane {
                name: kind.name.clone(),
                // The agent's own report when it gave one; the screen only
                // for an agent that has not.
                status: match t.reported_status() {
                    Some(state) => crate::agents::reported(state),
                    None => crate::agents::judge(kind, t.quiet_for(), &t.tail_rows(6), quiet_after),
                },
            });
            if prev == next {
                continue;
            }
            let pane = t.label().to_string();
            self.agent_events.extend(crate::agents::transition(
                &pane,
                prev.as_ref(),
                next.as_ref(),
            ));
            t.set_agent(next);
            changed = true;
        }
        if changed && self.agent_work_started() != previous_start {
            self.snapshot_agent_directories();
        }
        changed
    }

    /// Consume the agent transitions the last sample queued: a waiting agent
    /// is announced in the status bar (the chip and the pill already show
    /// it). Returns whether anything was said.
    pub(super) fn drain_agent_events(&mut self) -> bool {
        let mut said = false;
        while let Some(ev) = self.agent_events.pop_front() {
            // A gone agent with nothing left to review takes its lane with
            // it; one with a queue keeps it, since the files it changed
            // still need looking at (#345). The event is per PANE while the
            // lane is per NAME, so a second pane still running the same
            // agent — or an agent swap in one pane, which fires Gone then
            // Seated — must not take the shared lane down with it.
            if let crate::agents::AgentEvent::Gone { agent, .. } = &ev
                && self.agent_ledger.unreviewed_count(agent) == 0
                && !self
                    .terminals
                    .iter()
                    .any(|t| t.agent().is_some_and(|a| a.name == *agent))
            {
                let agent = agent.clone();
                // No decoration sync needed here, and deliberately so: the
                // guard above only lets this run when the lane has NOTHING
                // unreviewed, so it removes no row the Explorer is drawing
                // a dot for (#345).
                self.agent_ledger.forget(&agent);
            }
            if let crate::agents::AgentEvent::Waiting { pane, agent } = ev {
                self.status = format!("{agent} in {pane} is waiting for your input");
                said = true;
            }
        }
        said
    }

    /// `(agents seated, of which waiting)` across every pane, for the chip.
    pub(super) fn agent_counts(&self) -> (usize, usize) {
        let seated = self
            .terminals
            .iter()
            .filter(|t| t.agent().is_some())
            .count();
        let waiting = self
            .terminals
            .iter()
            .filter(|t| {
                t.agent()
                    .is_some_and(|a| a.status == crate::agents::AgentStatus::Waiting)
            })
            .count();
        (seated, waiting)
    }

    /// The agents whose panes are producing output right now (#345). A
    /// merely SEATED agent does not count: a quiet agent's pane is no
    /// reason to blame it for the user's own save.
    pub(super) fn working_agents(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .terminals
            .iter()
            .filter_map(|t| t.agent())
            .filter(|lane| lane.status == crate::agents::AgentStatus::Working)
            .map(|lane| lane.name.clone())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// A tab last synced after work started could already contain an
    /// intermediate write from this watcher batch.
    pub(super) fn agent_work_started(&self) -> Option<std::time::SystemTime> {
        self.terminals
            .iter()
            .filter_map(|t| t.agent_started())
            .min()
    }

    /// Record each changed file against every working agent, hashing its
    /// current content. A file that cannot be read right now is skipped
    /// rather than recorded at a stale hash.
    ///
    /// A DELETION is processed whether or not an agent is working: a file
    /// can be removed after its agent goes idle, and the row would
    /// otherwise sit in the queue forever pointing at a file that is not
    /// there (its lane staying visible with it). Only attribution — adding
    /// or updating a row — needs a working agent to attribute to.
    #[cfg(test)]
    pub(super) fn attribute_writes_to_working_agents(
        &mut self,
        changed: &std::collections::BTreeSet<PathBuf>,
    ) -> bool {
        self.attribute_writes_to_working_agents_with(changed, &std::collections::BTreeSet::new())
    }

    /// [`Self::attribute_writes_to_working_agents`], told which of `changed`
    /// the watcher reported created. A row this creates gets its implicit
    /// baseline (#1051) decided now, from what was true at this write: the
    /// open tab's text the sweep kept, else Local History and git, read on a
    /// job that settles the row's `Pending` baseline when it lands.
    pub(super) fn attribute_writes_to_working_agents_with(
        &mut self,
        changed: &std::collections::BTreeSet<PathBuf>,
        created: &std::collections::BTreeSet<PathBuf>,
    ) -> bool {
        let working = self.working_agents();
        let mut any = false;
        // Resolved once: the roots cannot change inside this loop, and on a
        // symlinked root the direct check never hits, so leaving it inside
        // would pay `files x roots` canonicalisations on every drain.
        let root_canons = self.root_canons();
        let started = self
            .agent_work_started()
            .unwrap_or_else(std::time::SystemTime::now);
        let mut reads = Vec::new();
        for orig in changed {
            // Only workspace files: an agent editing its own config under
            // $HOME is not part of this workspace's review queue. ANY root
            // counts, not just the primary — a secondary folder's files are
            // as much this session's work as the first folder's (#345).
            // Compare in the same spelling on both sides. The watcher reports
            // the realpath, while a root is stored as the user gave it — so on
            // macOS a workspace under /var arrives as /private/var and matches
            // no root. Every agent write was silently dropped and the queue
            // stayed empty with nothing failing. Any root reached through a
            // symlink has the same shape, which is ordinary on Linux too.
            //
            // The path is recorded in the form the ROOT uses, so the ledger's
            // keys match what the Explorer's rows are keyed on and a later
            // "mark reviewed" finds the row instead of adding a second.
            let Some(under_root) = self.path_under_roots(&root_canons, orig) else {
                continue;
            };
            let path = &under_root;
            match crate::agent_lane::read_baseline(path) {
                // Attribution needs someone to attribute to; a quiet
                // agent's pane is no reason to blame it for the user's
                // own save.
                crate::agent_lane::Baseline::Hash(hash) if !working.is_empty() => {
                    let first_write = working
                        .iter()
                        .any(|agent| !self.agent_ledger.has_entry(agent, path));
                    let pre_agent = if first_write {
                        self.pre_agent_token += 1;
                        let token = self.pre_agent_token;
                        let prior = self.agent_ledger.last_attributed_file(path);
                        reads.push(PreAgentRead {
                            path: path.clone(),
                            token,
                            written_hash: hash,
                            before_hash: prior.map(|r| r.current_hash),
                            prior_millis: prior.map(|r| r.last_write_millis),
                            buffer: self.pre_agent_buffers.remove(&pre_agent_key(path)),
                            created: created.contains(orig) || created.contains(path),
                            cutoff: std::fs::metadata(path)
                                .and_then(|m| m.modified())
                                .map_or(started, |stamp| stamp.min(started)),
                        });
                        crate::agent_lane::PreAgentBaseline::Pending { token }
                    } else {
                        crate::agent_lane::PreAgentBaseline::Unknown
                    };
                    any |= self
                        .agent_ledger
                        .record_write_with_baseline(path, hash, &working, pre_agent);
                }
                crate::agent_lane::Baseline::Hash(_) => {}
                // The agent deleted it: the row goes, rather than sitting in
                // the queue forever pointing at a file that is not there.
                crate::agent_lane::Baseline::Gone => {
                    any |= self.agent_ledger.forget_path(path);
                }
                // Unreadable this instant; the next write re-reports it.
                crate::agent_lane::Baseline::Unreadable => {}
            }
        }
        // A tab's kept pre-agent text is for the write this event reports:
        // once the event is in, attributed or not, it is spent. One left
        // behind would be offered to a later, unrelated first write.
        if !self.pre_agent_buffers.is_empty() {
            for path in changed {
                self.pre_agent_buffers.remove(&pre_agent_key(path));
            }
        }
        self.spawn_pre_agent_reads(reads);
        any
    }

    /// Start the job that decides each [`PreAgentRead`]'s baseline.
    fn spawn_pre_agent_reads(&mut self, reads: Vec<PreAgentRead>) {
        if reads.is_empty() {
            return;
        }
        let names: Vec<(PathBuf, u64)> = reads.iter().map(|r| (r.path.clone(), r.token)).collect();
        let history_root = self.history_root.clone();
        let job = crate::jobs::Job::spawn("agent baseline", crate::jobs::Start::Now, move || {
            let store = agent_baseline_store(&history_root);
            reads
                .iter()
                .map(|read| {
                    let baseline = read_pre_agent_baseline(&history_root, &store, read);
                    (read.path.clone(), read.token, baseline)
                })
                .collect()
        });
        match job {
            Ok(job) => {
                self.pre_agent_jobs
                    .push((agent_ledger_key(self.workspace_root()), names, job))
            }
            // No thread, no read: say there is no baseline rather than leave
            // the rows waiting forever.
            Err(_) => {
                for (path, token) in names {
                    self.agent_ledger.settle_pre_agent(
                        &path,
                        token,
                        crate::agent_lane::PreAgentBaseline::Unavailable,
                    );
                }
            }
        }
    }

    /// Settle the rows whose implicit-baseline read has landed (#1051).
    /// Returns whether any row changed, so its count gets drawn.
    pub(super) fn poll_pre_agent_reads(&mut self) -> bool {
        let mut changed = false;
        let mut i = 0;
        while i < self.pre_agent_jobs.len() {
            let settled = match self.pre_agent_jobs[i].2.poll() {
                crate::jobs::Poll::Pending => {
                    i += 1;
                    continue;
                }
                crate::jobs::Poll::Done(results) => results,
                // The crash notice has said so; the rows say there is no
                // baseline rather than wait forever.
                crate::jobs::Poll::Died => self.pre_agent_jobs[i]
                    .1
                    .iter()
                    .map(|(path, token)| {
                        (
                            path.clone(),
                            *token,
                            crate::agent_lane::PreAgentBaseline::Unavailable,
                        )
                    })
                    .collect(),
            };
            let (owner, _, _) = self.pre_agent_jobs.remove(i);
            changed |= self.finish_baselines(&owner, settled);
        }
        changed
    }

    pub(super) fn finish_baselines(
        &mut self,
        owner: &str,
        results: Vec<(PathBuf, u64, crate::agent_lane::PreAgentBaseline)>,
    ) -> bool {
        let active = owner == agent_ledger_key(self.workspace_root());
        let ledger = if active {
            &mut self.agent_ledger
        } else if let Some(ledger) = self.pending_ledgers.get_mut(owner) {
            ledger
        } else {
            return false;
        };
        let mut changed = false;
        for (path, token, baseline) in results {
            changed |= ledger.settle_pre_agent(&path, token, baseline);
        }
        if !active
            && !self.pre_agent_jobs.iter().any(|(root, _, _)| root == owner)
            && let Some(store) = &self.agent_ledger_store
            && Self::store_agent_ledger(store, owner.to_owned(), ledger)
        {
            self.pending_ledgers.remove(owner);
            // A workspace being prepared may have read the ledger as it was
            // before this, with nothing parked left to correct it.
            self.refresh_pending_workspace();
        }
        changed && active
    }

    /// Wait for every implicit-baseline read in flight and settle its rows.
    #[cfg(test)]
    pub(super) fn settle_pre_agent_reads(&mut self) {
        for (owner, names, job) in std::mem::take(&mut self.pre_agent_jobs) {
            let settled = job.wait().unwrap_or_else(|| {
                names
                    .into_iter()
                    .map(|(path, token)| {
                        (
                            path,
                            token,
                            crate::agent_lane::PreAgentBaseline::Unavailable,
                        )
                    })
                    .collect()
            });
            self.finish_baselines(&owner, settled);
        }
    }

    /// The baseline one agent-lane row diffs and counts against (#345,
    /// #1051), as raw bytes, whether it is a review, and the Local History
    /// snapshot it is when Restore Snapshot may write it back.
    ///
    /// A reviewed row uses exactly the snapshot recorded at its review. A
    /// never-reviewed row uses the implicit baseline decided at the agent's
    /// first write and nothing else: no live tab, index or `HEAD` is read
    /// here, since by now each may already hold the agent's change. Anything
    /// missing refuses rather than falls back to another baseline.
    fn agent_lane_baseline(
        history_root: &Path,
        agent: &str,
        row: &crate::agent_lane::LaneFile,
    ) -> Result<(Vec<u8>, bool, Option<u64>), String> {
        use crate::agent_lane::PreAgentBaseline;
        let path = &row.path;
        if let Some(expected_hash) = row.reviewed_hash {
            let Some(millis) = row.reviewed_millis else {
                return Err(format!(
                    "{} was reviewed before a snapshot existed - nothing to diff against",
                    path.display()
                ));
            };
            let holds = |file: &Path| {
                let content = std::fs::read(file).ok()?;
                (crate::agent_lane::content_hash(&content) == expected_hash).then_some(content)
            };
            // By its place in Local History, and when the path has come to
            // name another file since, by the copy kept under the path itself.
            let content = crate::history::snapshot_file_in(history_root, path, millis)
                .and_then(|file| holds(&file))
                .or_else(|| {
                    let store = agent_baseline_store(history_root);
                    crate::history::entries_in_resolved(&store, path, path)
                        .iter()
                        .find_map(|snap| holds(&snap.file))
                });
            let Some(content) = content else {
                return Err(format!(
                    "The snapshot {} was reviewed against is no longer available",
                    path.display()
                ));
            };
            return Ok((content, true, Some(millis)));
        }
        // croft's own copies go by the path as the row has it, wherever a link
        // in it leads by now.
        let read = |root: &Path, millis: u64| {
            let own = (root != history_root)
                .then(|| crate::history::snapshot_file_in_resolved(root, path, path, millis));
            own.unwrap_or_else(|| crate::history::snapshot_file_in(root, path, millis))
                .and_then(|file| std::fs::read(file).ok())
                .ok_or_else(|| {
                    format!(
                        "The copy of {} from before {agent} changed it is no longer available",
                        path.display()
                    )
                })
        };
        match row.pre_agent {
            PreAgentBaseline::History { millis } => {
                Ok((read(history_root, millis)?, false, Some(millis)))
            }
            PreAgentBaseline::HistoryCopy {
                millis,
                copy_millis,
            } => Ok((
                read(&agent_baseline_store(history_root), copy_millis)?,
                false,
                Some(millis),
            )),
            PreAgentBaseline::Captured { millis } => Ok((
                read(&agent_baseline_store(history_root), millis)?,
                false,
                None,
            )),
            PreAgentBaseline::Empty => Ok((Vec::new(), false, None)),
            PreAgentBaseline::Pending { .. } => Err(format!(
                "Still reading what {} held before {agent} changed it",
                path.display()
            )),
            PreAgentBaseline::Unknown | PreAgentBaseline::Unavailable => Err(format!(
                "{} has not been reviewed yet, and croft has no record of it from before {agent} changed it",
                path.display()
            )),
        }
    }

    /// Both sides of an agent-lane row's diff and `+n −m` (#345, #1051),
    /// decoded as the file's tab decodes it (UTF-8 when no tab has it, a
    /// byte-order mark first). Refuses a side that is not text in that
    /// encoding: decoding it lossily turns different bytes into the same
    /// replacement characters, and a count of `+0 −0` for a changed file
    /// tells the reviewer there is nothing to look at.
    pub(super) fn agent_lane_texts(
        &self,
        agent: &str,
        row: &crate::agent_lane::LaneFile,
    ) -> Result<AgentLaneTexts, String> {
        Self::read_lane_texts(
            &self.history_root,
            self.lane_tab_encoding(&row.path),
            agent,
            row,
        )
    }

    pub(super) fn lane_tab_encoding(&self, path: &Path) -> Option<&'static encoding_rs::Encoding> {
        self.editor_layout
            .all_groups(&self.editor)
            .flat_map(|g| g.editors.iter())
            .find(|e| e.diff.is_none() && e.path.as_deref() == Some(path))
            .map(|e| e.encoding)
    }

    pub(super) fn read_lane_texts(
        history_root: &Path,
        encoding: Option<&'static encoding_rs::Encoding>,
        agent: &str,
        row: &crate::agent_lane::LaneFile,
    ) -> Result<AgentLaneTexts, String> {
        let path = &row.path;
        let encoding = encoding.unwrap_or_else(|| {
            crate::file_encoding::declared_for(path, crate::editorconfig::for_file(path).charset)
                .map_or(encoding_rs::UTF_8, |c| c.encoding)
        });
        if std::fs::metadata(path).is_ok_and(|m| m.len() > crate::agent_lane::MAX_HASH_BYTES) {
            return Err(format!("{} is too large to diff", path.display()));
        }
        let (baseline, reviewed, restore_millis) =
            Self::agent_lane_baseline(history_root, agent, row)?;
        let disk =
            std::fs::read(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
        let decode = |bytes: &[u8]| {
            if let Some((bom, len)) = encoding_rs::Encoding::for_bom(bytes) {
                return bom
                    .decode_without_bom_handling_and_without_replacement(&bytes[len..])
                    .map(|s| s.into_owned());
            }
            crate::widgets::editor::decode_blob(bytes, encoding)
        };
        let (Some(before), Some(after)) = (decode(&baseline), decode(&disk)) else {
            return Err(format!(
                "{} is not {} text - its changes cannot be shown line by line",
                path.display(),
                encoding.name()
            ));
        };
        Ok(AgentLaneTexts {
            before,
            after,
            reviewed,
            restore: restore_millis.map(|millis| (millis, baseline)),
            encoding,
        })
    }

    /// `path` expressed under whichever workspace root owns it, or `None`
    /// when no root does.
    ///
    /// Tries the path as given first — the common case, costing nothing —
    /// then compares canonicalised, which is what a file watcher's realpath
    /// needs to match a root the user spelled with a symlink in it. The
    /// returned path is rooted the way the ROOT is spelled, so everything
    /// keyed on it agrees with the Explorer's rows.
    ///
    /// A DELETED path still resolves. `canonicalize` stats the final
    /// component and fails with `ENOENT` on a path that is gone — which is
    /// exactly what a deletion event carries, so resolving the whole path
    /// would make the ledger's `forget_path` arm unreachable and strand rows
    /// on files that no longer exist. The walk therefore resolves the
    /// deepest ancestor that DOES exist and re-attaches the tail: a deleted
    /// file's parent directory is almost always still there, and when it is
    /// not the walk keeps climbing.
    ///
    /// Longest prefix wins, mirroring `WorkspaceRoots::owning_root`: with
    /// nested roots the deeper one owns the path, and picking the first
    /// match instead would make the ledger's key depend on the order the
    /// user added folders.
    /// The roots are resolved by the CALLER so a loop over many changed
    /// paths can hoist the canonicalisation, which depends only on the root
    /// set and cannot change between iterations. Not a cache — there is
    /// nothing to invalidate, because the value does not outlive the loop
    /// that computes it.
    pub(super) fn path_under_roots(
        &self,
        root_canons: &[(PathBuf, PathBuf)],
        path: &Path,
    ) -> Option<PathBuf> {
        // The direct check FIRST, and that ordering is load-bearing rather
        // than merely quick. If an intermediate directory is itself a
        // symlink pointing outside the workspace, resolving the whole path
        // would land the result outside the root; hitting on the spelled
        // path here means the walk below never sees that case.
        if self.roots.owning_root(path).is_some() {
            return Some(path.to_path_buf());
        }
        let canon = canonicalize_existing_ancestor(path)?;
        root_canons
            .iter()
            .cloned()
            .filter_map(|(spelled, canon_root)| {
                let rel = canon.strip_prefix(&canon_root).ok()?;
                Some((canon_root.components().count(), spelled.join(rel)))
            })
            .max_by_key(|(depth, _)| *depth)
            .map(|(_, joined)| joined)
    }

    /// Each root as `(spelling, canonical)`.
    ///
    /// Recomputed per call rather than cached on `App`: the set is one or
    /// two entries in practice, and this runs only when a path failed the
    /// direct check — i.e. on a symlinked root, where it is the price of the
    /// feature working at all. A cache here would need invalidating from
    /// every root mutation, which is more ways to be wrong than it saves.
    pub(super) fn root_canons(&self) -> Vec<(PathBuf, PathBuf)> {
        self.roots
            .iter()
            .map(|r| {
                (
                    r.to_path_buf(),
                    std::fs::canonicalize(r).unwrap_or_else(|_| r.to_path_buf()),
                )
            })
            .collect()
    }

    /// Called from every place the ledger's CONTENT changes, rather than on
    /// a schedule: a decoration that lags the thing it describes is worse
    /// than none, because "no dot" is exactly what a reviewed file looks
    /// like, so a stale one says the user reviewed something they did not.
    ///
    /// Every site that mutates the ledger's content calls this, and here is
    /// why that is all of them. `record_write`
    /// and `forget_path` both run under the fs-watch drain, behind
    /// `attribute_writes_to_working_agents`'s return; `mark_reviewed` under
    /// `mark_agent_file_reviewed`; `mark_lane_reviewed` under
    /// `mark_agent_lane_reviewed`; `forget_path` again from
    /// `remove_workspace_folder`. Of the ledger's other `&mut self`
    /// methods, `note_dropped_events` and `settle_if_empty` move only the
    /// incomplete flag and cannot change the set, and `forget` is reachable
    /// only behind a guard that requires the lane to be empty already.
    pub(super) fn sync_agent_lane_decorations(&mut self) {
        let paths = self.agent_ledger.unreviewed_paths();
        // Skip the Arc swap when both sides are empty, which is the common
        // shape early in a session and after a review clears the queue.
        if paths.is_empty() && self.tree.agent_touched.is_empty() {
            return;
        }
        self.tree.agent_touched = std::sync::Arc::new(paths);
    }

    /// Snapshot `bytes` as `path`'s review baseline and return the millis
    /// that names it (#345).
    ///
    /// The store is only ever written by croft's OWN saves; the agent-write
    /// path that creates lane rows records nothing. So adopting whatever
    /// snapshot happened to be newest anchored the review to an unrelated
    /// earlier save and then labelled the diff "(reviewed)" — the exact
    /// "baseline other than the one claimed" the diff refuses elsewhere.
    /// Recording here is what makes the anchor name the reviewed content.
    ///
    /// `record_in` dedupes identical content and, inside the merge window,
    /// REPLACES the newest entry instead of appending — so the snapshot that
    /// ends up holding these bytes need not be at `millis`. Read the store
    /// back rather than assuming, and return `None` when nothing holds them:
    /// history is best-effort, and a row with no anchor is still reviewed,
    /// it just cannot show a diff.
    pub(super) fn record_review_baseline(
        history_root: &Path,
        path: &Path,
        bytes: &[u8],
    ) -> Option<u64> {
        let millis = now_millis();
        // Kept: an autosave seconds later must not replace the baseline the
        // review diff points at, nor may this replace the user's own save.
        let _ = crate::history::record_kept_in(history_root, path, bytes, millis);
        crate::history::entries_in(history_root, path)
            .into_iter()
            .find(|s| std::fs::read(&s.file).is_ok_and(|held| held == bytes))
            .map(|s| s.millis)
    }

    /// Keep `bytes` in croft's own `store` under `path` exactly as spelled, so
    /// the copy is found again whatever a link in it leads to (#983).
    pub(super) fn record_agent_copy(store: &Path, path: &Path, bytes: &[u8]) -> Option<u64> {
        crate::history::record_kept_resolved_in(store, path, bytes, now_millis()).ok()
    }

    /// Record what `path` held when it was reviewed: in Local History, and a
    /// copy of croft's own that a redirected link doesn't hide.
    fn record_reviewed(history_root: &Path, path: &Path, bytes: &[u8]) -> Option<u64> {
        let store = agent_baseline_store(history_root);
        let _ = Self::record_agent_copy(&store, path, bytes);
        Self::record_review_baseline(history_root, path, bytes)
    }

    /// Agents: Review a Changed File (#345): every lane's files in a picker,
    /// labelled as the AGENT LANE section labels them; Enter opens the
    /// chosen file's diff since review, as a click on its row does.
    pub(super) fn pick_agent_lane_file(&mut self) {
        use crate::widgets::agent_lane::LaneRow;
        use crate::widgets::list_picker::{ListPicker, ListPurpose, ListRow};
        let mut rows = Vec::new();
        self.pending_lane_picks.clear();
        for row in self.agent_lane_panel_rows(true) {
            if let LaneRow::File {
                agent,
                path,
                label,
                unreviewed,
                changes,
            } = row
            {
                let mark = if unreviewed { "\u{25cf}" } else { " " };
                let counts = changes
                    .filter(|&(a, r)| a + r > 0)
                    .map(|(a, r)| format!("  +{a} \u{2212}{r}"))
                    .unwrap_or_default();
                rows.push(ListRow {
                    id: self.pending_lane_picks.len().to_string(),
                    label: format!("{mark} {label}  ({agent}){counts}"),
                });
                self.pending_lane_picks.push((agent, path));
            }
        }
        if rows.is_empty() {
            self.status = String::from("No agent has changed a file");
            return;
        }
        self.replace_list_picker(ListPicker::new(
            ListPurpose::AgentLaneFile,
            String::from("Review a file an agent changed"),
            rows,
        ));
    }

    /// Populate counts as they arrive even if the sidebar is hidden.
    /// The selected file may have moved when another write arrived.
    pub(super) fn refresh_lane_picker(&mut self) {
        use crate::widgets::list_picker::ListPurpose;
        if !self
            .list_picker
            .as_ref()
            .is_some_and(|p| matches!(p.purpose, ListPurpose::AgentLaneFile))
        {
            return;
        }
        let Some(old) = self.list_picker.take() else {
            return;
        };
        let selected = old
            .selected_row()
            .and_then(|r| r.id.parse::<usize>().ok())
            .and_then(|i| self.pending_lane_picks.get(i))
            .cloned();
        self.pick_agent_lane_file();
        if let Some(picker) = self.list_picker.as_mut() {
            let id = self
                .pending_lane_picks
                .iter()
                .position(|p| Some(p) == selected.as_ref())
                .map(|i| i.to_string())
                .unwrap_or_default();
            picker.restore_view(old.query, old.cursor, &id, old.selected, old.scroll);
        }
    }

    /// Diff one agent-lane row against the snapshot it was reviewed against
    /// (#345) or, never reviewed, against what the file held before the agent
    /// first wrote it (#1051), labelled `(reviewed)` or `(before <agent>)`.
    ///
    /// Refuses rather than falling back to a different baseline. A reviewed
    /// row whose snapshot was never recorded or has since been PRUNED — the
    /// store keeps 50 per file against a 1s autosave, so this is a live case,
    /// not only a legacy one — says so, and so does a never-reviewed row whose
    /// content from before the agent croft has no record of. A diff against a
    /// baseline other than the one claimed is worse than no diff, because the
    /// user cannot see which one they got.
    pub(crate) fn diff_agent_lane_row(&mut self, agent: &str, path: &Path) {
        // "Restore Snapshot" writes to the path recorded here, and only
        // `open_timeline_diff` cleared it. Browsing a.txt's timeline and then
        // opening this diff on b.txt left restore armed at a.txt, so the
        // command would overwrite a file the user was not even looking at.
        // Disarm on every exit below, including the refusals: a refused diff
        // leaves the PREVIOUS diff on screen, and arming restore to that is
        // exactly the stale pairing this guards.
        self.history_restore = None;
        self.history_restore_target = None;
        let Some(row) = self
            .agent_ledger
            .lane(agent)
            .into_iter()
            .find(|f| f.path == path)
            .cloned()
        else {
            self.status = format!("{} is not in {agent}'s lane", path.display());
            return;
        };
        let texts = match self.agent_lane_texts(agent, &row) {
            Ok(texts) => texts,
            Err(msg) => {
                self.status = msg;
                return;
            }
        };
        let rel = self
            .roots
            .owning_root(path)
            .and_then(|root| path.strip_prefix(root).ok())
            .or_else(|| path.strip_prefix(&self.tree.root).ok())
            .map(|r| r.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let label = std::path::PathBuf::from(if texts.reviewed {
            format!("{rel} (reviewed)")
        } else {
            format!("{rel} (before {agent})")
        });
        // The working side is the file on disk, as the row's count is: the
        // agent's writes are there, and a tab's unsaved text is the user's.
        if let Err(e) = self.editor.open_head_diff_with_texts(
            label,
            &texts.before,
            &texts.after,
            path,
            false,
            false,
        ) {
            self.status = format!("Could not open the reviewed diff: {e}");
            return;
        }
        self.tag_open_diff(crate::widgets::diff::DiffSource::FixedLeft {
            left_text: texts.before,
        });
        // A later write re-diffs the view in place, decoded the same way.
        if let Some(diff) = self.editor.diff.as_mut() {
            diff.text_encoding = texts.encoding;
        }
        // Armed only to a real Local History snapshot, matching
        // `open_timeline_diff`: "Restore Snapshot" puts back the version on
        // screen. A tab's re-encoded text or a git blob is never written
        // back as if it were the file's original bytes.
        self.history_restore = texts
            .restore
            .map(|(millis, content)| (path.to_path_buf(), millis, content));
        self.history_restore_target = self
            .history_restore
            .as_ref()
            .map(|(p, _, _)| crate::history::resolved_path(p));
        self.history_restore_seats = self
            .history_restore
            .as_ref()
            .zip(self.history_restore_target.as_deref())
            .and_then(|((p, millis, content), target)| {
                crate::history::seats_of_content(&self.history_root, p, target, *millis, content)
            })
            .unwrap_or_default();
        self.focus_pane(Pane::Editor);
        self.status = if texts.reviewed {
            format!("{rel}: changes since you last reviewed it")
        } else {
            format!("{rel}: changes since before {agent} wrote")
        };
    }

    /// Mark one file reviewed in one agent's lane (#345): the content on
    /// DISK now becomes the baseline, so the row returns only on a later
    /// write.
    pub(crate) fn mark_agent_file_reviewed(&mut self, agent: &str, path: &Path) -> bool {
        let changed = self.mark_agent_file_reviewed_inner(agent, path);
        if changed {
            self.sync_agent_lane_decorations();
        }
        changed
    }

    pub(super) fn mark_agent_file_reviewed_inner(&mut self, agent: &str, path: &Path) -> bool {
        // A file too big to hash is too big to snapshot: `read_baseline`
        // stamps those from metadata rather than slurping 4 MiB+, and
        // copying one into the history store on every review would be worse.
        // It reviews with NO anchor - honest, and the diff then says it has
        // nothing to compare against.
        if std::fs::metadata(path).is_ok_and(|m| m.len() > crate::agent_lane::MAX_HASH_BYTES) {
            return match crate::agent_lane::read_baseline(path) {
                crate::agent_lane::Baseline::Hash(hash) => {
                    self.agent_ledger.mark_reviewed(agent, path, hash, None)
                }
                crate::agent_lane::Baseline::Gone => self.agent_ledger.forget_path(path),
                crate::agent_lane::Baseline::Unreadable => {
                    self.status = format!("Could not read {} to mark it reviewed", path.display());
                    false
                }
            };
        }
        // One read, used for BOTH the hash and the snapshot: reading twice
        // lets a write land in between, and the baseline would then be a hash
        // of content the anchor does not hold.
        match std::fs::read(path) {
            Ok(bytes) => {
                let hash = crate::agent_lane::content_hash(&bytes);
                let snap = Self::record_reviewed(&self.history_root, path, &bytes);
                self.agent_ledger.mark_reviewed(agent, path, hash, snap)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.agent_ledger.forget_path(path)
            }
            // Unreadable right now is NOT reviewed: say so instead of
            // clearing content the user has not seen.
            Err(_) => {
                self.status = format!("Could not read {} to mark it reviewed", path.display());
                false
            }
        }
    }

    /// Mark an agent's whole lane reviewed (#345).
    pub(crate) fn mark_agent_lane_reviewed(&mut self, agent: &str) -> usize {
        let root = self.history_root.clone();
        // Same contract as the single-file path: the anchor must hold the
        // bytes that were hashed, so read once and snapshot THOSE. Reading
        // separately in the two closures would let a write land between them.
        let (reviewed, dropped) = self.agent_ledger.mark_lane_reviewed(agent, |path| {
            // Too big to hash is too big to snapshot: stamp it and
            // review with no anchor, as the single-file path does.
            if std::fs::metadata(path).is_ok_and(|m| m.len() > crate::agent_lane::MAX_HASH_BYTES) {
                return (crate::agent_lane::read_baseline(path), None);
            }
            match std::fs::read(path) {
                Ok(bytes) => (
                    crate::agent_lane::Baseline::Hash(crate::agent_lane::content_hash(&bytes)),
                    Self::record_reviewed(&root, path, &bytes),
                ),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    (crate::agent_lane::Baseline::Gone, None)
                }
                Err(_) => (crate::agent_lane::Baseline::Unreadable, None),
            }
        });
        // A file that vanished was not REVIEWED; saying so would tell the
        // user they looked at something that is not there.
        let gone = match dropped {
            0 => String::new(),
            1 => String::from(", 1 gone"),
            n => format!(", {n} gone"),
        };
        self.status = match reviewed {
            0 if dropped == 0 => format!("{agent}: nothing waiting for review"),
            0 => format!("{agent}: nothing to review{gone}"),
            1 => format!("{agent}: 1 file marked reviewed{gone}"),
            n => format!("{agent}: {n} files marked reviewed{gone}"),
        };
        if reviewed + dropped > 0 {
            self.sync_agent_lane_decorations();
        }
        reviewed + dropped
    }

    /// Focus the first waiting agent's pane, else the first seated one. Goes
    /// through `set_bottom_panel_tab` like `captures_open_selected`, so a
    /// click from the editor with the panel collapsed reveals the pane
    /// rather than focusing something the user cannot see.
    pub(super) fn focus_agent_pane(&mut self) {
        let pick = self
            .terminals
            .iter()
            .position(|t| {
                t.agent()
                    .is_some_and(|a| a.status == crate::agents::AgentStatus::Waiting)
            })
            .or_else(|| self.terminals.iter().position(|t| t.agent().is_some()));
        match pick {
            Some(idx) => {
                self.reveal_terminal_pane(idx);
                self.set_bottom_panel_tab(BottomPanelTab::Terminal);
            }
            // The chip is showing a review queue whose agents have all gone:
            // a click that silently did nothing was the worst of the three
            // options (#345 review).
            None => self.run_command(crate::widgets::command_palette::Command::ShowAgentLane),
        }
    }

    /// CAPTURES: ask the resident Navigator about the selected captured line
    /// (#372). The line, the trigger that caught it, and the pane rows around
    /// it (redacted like any text that leaves a pane, #360) ride the ask. A
    /// `path:line` in the line opens that file first so the reply lands as
    /// a comment box at the referenced line; otherwise the ask is anchored
    /// on the active file, and with no file at all it says so.
    pub(crate) fn ask_navigator_about_capture(&mut self) {
        let Some(entry) = self.captures.selected_entry().cloned() else {
            self.status = String::from("No captured line is selected");
            return;
        };
        let Some(host) = &self.pair.host else {
            self.status =
                String::from("Navigator is not active (run croft pair in this workspace)");
            return;
        };
        if host.is_busy() {
            self.status = format!("{} is mid-turn; wait for it to finish", host.name());
            return;
        }
        let name = host.name().to_string();
        let (idx, anchor) = self.capture_pane(&entry);
        // The rows around the line, if it is still in the scrollback; the
        // line alone otherwise.
        let needle: String = entry.line.trim_end().chars().take(60).collect();
        let context: Vec<String> = match self.terminals.get(idx) {
            Some(t) => match t.find_captured_line(&needle, anchor) {
                Some(line) => {
                    let (lines, top) = t.grid_lines();
                    let hit = usize::try_from(line - top).unwrap_or(0);
                    crate::widgets::captures::context_window(
                        &lines,
                        hit,
                        crate::widgets::captures::ASK_CONTEXT_ROWS,
                    )
                }
                None => vec![entry.line.clone()],
            },
            None => vec![entry.line.clone()],
        };
        // Anchor: the file the line names, else the active file.
        let referenced = crate::widgets::captures::first_file_ref(&entry.line)
            .and_then(|fr| self.resolve_pane_path(idx, &fr.path).map(|abs| (abs, fr)))
            .filter(|(abs, _)| abs.is_file());
        let opened = match referenced {
            Some((abs, fr)) => self.open_resolved_file_ref(&abs, fr.line, fr.column, fr.end_line),
            None => false,
        };
        let Some(file) = self
            .editor
            .path
            .as_ref()
            .and_then(|p| collab_file_key(&self.tree.root, p))
        else {
            self.status = String::from(
                "Ask Navigator: the captured line names no workspace file and none is open",
            );
            return;
        };
        let row = self.editor.cursor_row;
        let range = (row, row);
        // Every part of the ask is masked here, the line and the trigger
        // message included: a capture is stored raw (#360).
        let triggers = self.triggers.clone();
        let (instruction, selection) =
            crate::widgets::captures::ask_prompt(&entry, &context, |t| {
                crate::triggers::mask_text(t, &triggers, false)
            });
        let content = self.editor.lines.join("\n");
        let Some(host) = &self.pair.host else {
            // Unreachable today (nothing above touches the host), but a
            // silent return would leave the jump's status reading as success.
            self.status = String::from("Navigator is not active");
            return;
        };
        match host.send_ask_turn(&file, range, &selection, &instruction, &content) {
            Ok(()) => {
                // Always name the anchor: when the line's own file did not
                // open, the ask went to the active file and the user must
                // see which.
                self.status = format!(
                    "Asked {name} about the captured line, anchored at {file}:{}{}",
                    row + 1,
                    if opened { "" } else { " (the active file)" }
                );
                self.begin_navigator_turn(file, row);
            }
            Err(e) => self.status = format!("Ask Navigator failed: {e}"),
        }
    }

    /// PROBLEMS: Fix with Navigator (#374). Opens the file at the diagnostic
    /// and sends the navigator an ask turn built from the diagnostic
    /// (message, source, position) with the server's quick fixes as
    /// `hints`, anchored on the diagnostic's line. The navigator's edit
    /// streams into the buffer under its caret exactly as any ask does, so
    /// every safety property of that path holds: visible, cancellable with
    /// `Cmd+K X` (which reverts the streamed text), never written to disk by
    /// the navigator. The row wears a spinner until the turn ends, and the
    /// server's next publish clears or updates it.
    ///
    /// With no navigator seated the action says so rather than doing
    /// nothing; the menu model has no disabled state (#372's shape).
    pub(crate) fn fix_problem_with_navigator(
        &mut self,
        path: PathBuf,
        item: crate::widgets::problems::ProblemItem,
        hints: Vec<String>,
    ) {
        let Some(host) = &self.pair.host else {
            self.status =
                String::from("Navigator is not active (run croft pair in this workspace)");
            return;
        };
        if host.is_busy() {
            self.status = format!("{} is mid-turn; wait for it to finish", host.name());
            return;
        }
        let name = host.name().to_string();
        // Land on the diagnostic first: the turn is anchored on the active
        // file, and the navigator's caret parks where the user is looking.
        let opened = if item.col_utf16 {
            self.open_at_utf16(&path, item.line, item.col)
        } else {
            self.open_at(&path, item.line as usize, item.col as usize)
        };
        if let Err(e) = opened {
            self.status = format!("Fix with Navigator: open failed: {e}");
            return;
        }
        let Some(file) = self
            .editor
            .path
            .as_ref()
            .and_then(|p| collab_file_key(&self.tree.root, p))
        else {
            self.status = String::from("Fix with Navigator: the file is outside the workspace");
            return;
        };
        let row = (item.line as usize).min(self.editor.lines.len().saturating_sub(1));
        let selection = self.editor.lines.get(row).cloned().unwrap_or_default();
        let instruction = crate::widgets::problems::fix_prompt(&item, &file, &hints);
        let content = self.editor.lines.join("\n");
        let Some(host) = &self.pair.host else {
            // Unreachable today (the open above does not touch the seat),
            // but a silent return would leave the jump's status as success.
            self.status = String::from("Navigator is not active");
            return;
        };
        match host.send_ask_turn(&file, (row, row), &selection, &instruction, &content) {
            Ok(()) => {
                let what: String = item
                    .message
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(60)
                    .collect();
                self.status = format!(
                    "Asked {name} to fix {file}:{}: {what} (Cmd+K X cancels)",
                    row + 1
                );
                self.begin_navigator_turn(file, row);
                self.problems.fixing = Some((path, item.line));
                self.problems_fix_started = Some(std::time::Instant::now());
            }
            Err(e) => self.status = format!("Fix with Navigator failed: {e}"),
        }
    }

    /// The diagnostic under the caret in the active file, as a PROBLEMS
    /// item, for the `Cmd+.` and palette entry points of Fix with Navigator
    /// (#374). The first diagnostic covering the caret row wins; its source
    /// is recovered from the per-server store, since the editor's overlay
    /// does not carry it.
    pub(crate) fn navigator_fix_candidate(
        &self,
    ) -> Option<(PathBuf, crate::widgets::problems::ProblemItem)> {
        let path = self.editor.path.clone()?;
        let row = self.editor.cursor_row as u32;
        let d = self
            .editor
            .diagnostics_in_line_range(row, row)
            .into_iter()
            .next()?;
        let source = self
            .lsp
            .diagnostics
            .get(&path)
            .and_then(|by_server| {
                by_server.iter().find_map(|(server, diags)| {
                    diags
                        .iter()
                        .any(|x| {
                            x.start_line == d.start_line
                                && x.start_char == d.start_char
                                && x.message == d.message
                        })
                        .then(|| diagnostics_source(server).to_string())
                })
            })
            .unwrap_or_default();
        Some((
            path,
            crate::widgets::problems::ProblemItem {
                line: d.start_line,
                col: d.start_char,
                col_utf16: true,
                severity: d.severity,
                message: d.message,
                source,
                code: d.code,
                related: Vec::new(),
            },
        ))
    }

    /// Stop the PROBLEMS-row spinner: the fix turn ended, was cancelled, or
    /// the seat is gone (#374).
    pub(super) fn clear_problem_fix(&mut self) {
        self.problems.fixing = None;
        self.problems_fix_started = None;
    }

    /// Monotonic phase while a Fix with Navigator turn streams, so the loop
    /// repaints its spinner; `0` otherwise, so it never wakes the renderer
    /// idle (the same contract as the update spinner).
    pub(super) fn problems_fix_spinner_phase(&self) -> u128 {
        match self.problems_fix_started {
            Some(t) => t.elapsed().as_millis() / UPDATE_SPINNER_FRAME_MS,
            None => 0,
        }
    }

    /// `root`'s saved agent review queue (#345), less files deleted while
    /// croft was closed; an empty one when nothing is saved or there is no
    /// store.
    pub(super) fn load_agent_ledger(&self, root: &Path) -> crate::agent_lane::AgentLedger {
        Self::read_agent_ledger(self.agent_ledger_store.as_deref(), &agent_ledger_key(root))
    }

    pub(super) fn read_agent_ledger(
        store: Option<&Path>,
        key: &str,
    ) -> crate::agent_lane::AgentLedger {
        let Some(store) = store else {
            return crate::agent_lane::AgentLedger::new();
        };
        let map: std::collections::HashMap<String, crate::agent_lane::AgentLedger> =
            std::fs::read_to_string(store)
                .ok()
                .and_then(|raw| serde_json::from_str(&raw).ok())
                .unwrap_or_default();
        map.get(key)
            .cloned()
            .map(|l| l.restored(Path::exists))
            .unwrap_or_default()
    }

    /// Save the agent review queue under this workspace's key when it has
    /// changed since the last save: at most once a second from the frame
    /// loop, or at once when `now` (leaving the workspace). An emptied
    /// queue removes the key rather than keeping an empty entry.
    pub(super) fn persist_agent_ledger(&mut self, now: bool) {
        let Some(store) = self.agent_ledger_store.clone() else {
            return;
        };
        let generation = self.agent_ledger.generation();
        let (saved, at) = self.agent_ledger_saved;
        if !now && at.elapsed() < std::time::Duration::from_secs(1) {
            return;
        }
        // Retry failed inactive saves on the normal persistence cadence.
        let waiting = self.pending_ledgers.len();
        self.pending_ledgers.retain(|key, ledger| {
            self.pre_agent_jobs.iter().any(|(owner, _, _)| owner == key)
                || !Self::store_agent_ledger(&store, key.clone(), ledger)
        });
        if self.pending_ledgers.len() < waiting {
            // As in `finish_baselines`: a workspace being prepared may have
            // read the store before this.
            self.refresh_pending_workspace();
        }
        self.agent_ledger_saved.1 = std::time::Instant::now();
        if generation == saved {
            return;
        }
        let key = agent_ledger_key(self.workspace_root());
        if Self::store_agent_ledger(&store, key, &self.agent_ledger) {
            self.agent_ledger_saved.0 = generation;
        } else if now {
            self.pending_ledgers.insert(
                agent_ledger_key(self.workspace_root()),
                self.agent_ledger.clone(),
            );
        }
    }

    fn store_agent_ledger(
        store: &Path,
        key: String,
        ledger: &crate::agent_lane::AgentLedger,
    ) -> bool {
        let result = crate::workspace::update_json_store::<crate::agent_lane::AgentLedger, _>(
            store,
            |map| {
                if ledger.is_empty() {
                    map.remove(&key);
                } else {
                    map.insert(key.clone(), ledger.clone());
                }
            },
        );
        if let Err(e) = result {
            crate::output::push(
                "Agents",
                crate::output::OutputLevel::Error,
                &format!("Could not save the agent review queue: {e}"),
            );
            return false;
        }
        true
    }
}

/// A lane's agent, started once the lane is a workspace root.
pub(super) struct LaneLaunch {
    pub(super) lane: PathBuf,
    /// The `uid` of the lane's terminal pane.
    pub(super) pane: u64,
    pub(super) command: String,
}

/// The TurnDone status fragment for a turn's notes: the file is named only
/// when every note landed in the SAME file. "3 comments in b.rs" was a lie
/// when two of them sat in a.rs (F4 only cycles the active file, so the
/// name tells the user where to look).
pub(super) fn turn_note_summary(
    notes: usize,
    files: &std::collections::BTreeSet<String>,
) -> String {
    let plural = if notes == 1 { "comment" } else { "comments" };
    match files.len() {
        0 => format!("{notes} {plural}"),
        1 => format!(
            "{notes} {plural} in {}",
            files.iter().next().expect("len checked")
        ),
        n => format!("{notes} {plural} across {n} files"),
    }
}

/// Index of the next navigator note to visit from `here` = (row, index of
/// the currently focused note, or `usize::MAX` when the walk starts from a
/// bare caret row): the note with the smallest (row, index) strictly greater
/// than `here`, wrapping to the smallest overall. The index tie-break makes
/// every note on a shared row reachable - the reply flow anchors the
/// navigator's answer on the answered note's own row, and a row-only walk
/// could never step from the first co-anchored note to the second.
pub(super) fn next_note_by_row(notes: &[(u64, usize, String)], here: (usize, usize)) -> usize {
    notes
        .iter()
        .enumerate()
        .filter(|(i, (_, row, _))| (*row, *i) > here)
        .min_by_key(|(i, (_, row, _))| (*row, *i))
        .or_else(|| {
            notes
                .iter()
                .enumerate()
                .min_by_key(|(i, (_, row, _))| (*row, *i))
        })
        .map(|(i, _)| i)
        .unwrap_or(0)
}

/// The text a lane's Explorer root row wears after its name (#348): the
/// branch, then the seated agent as the pane pill shows it (`◆ claude ●`),
/// or the configured agent's bare name while nothing is seated yet, or
/// nothing more for a plain-shell lane.
pub(super) fn lane_root_badge(
    branch: &str,
    seated: Option<&crate::agents::AgentLane>,
    configured: Option<&str>,
) -> String {
    match (seated, configured) {
        (Some(agent), _) => format!(
            "{branch} \u{b7} \u{25c6} {} {}",
            agent.name,
            agent.status.glyph()
        ),
        (None, Some(agent)) => format!("{branch} \u{b7} {agent}"),
        (None, None) => branch.to_string(),
    }
}

/// What a lane pane's fresh shell is fed to start its agent (#348): the
/// line cleared first, as `run_project_task` does, so a half-typed line
/// cannot concatenate with the command.
pub(super) fn lane_launch_input(cmd: &str) -> String {
    format!("{}{cmd}\r", crate::widgets::terminal::CLEAR_TYPED_LINE)
}

/// The per-workspace agent review queues (#345), keyed by
/// [`agent_ledger_key`].
pub(super) fn agent_ledger_store_path() -> PathBuf {
    croft_cache_dir().join("agent_lane.json")
}

/// A workspace's key in the agent review store: its canonical root, so the
/// save and the load agree however the root was spelled.
pub(super) fn agent_ledger_key(root: &Path) -> String {
    std::fs::canonicalize(root)
        .unwrap_or_else(|_| root.to_path_buf())
        .display()
        .to_string()
}

/// Action verb parsed from a participant-action row id (`grant:3` etc.).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum ParticipantVerb {
    Grant,
    Revoke,
    Deny,
    Kick,
}

/// How long a peer's caret keeps its name tag after it last moved (VS Code
/// Live Share shows the name while the cursor works, then collapses to the
/// bare colored cell).
pub(super) const CARET_LABEL_FADE: std::time::Duration = std::time::Duration::from_secs(2);

/// The typing pause that arms a proactive navigator look: long enough that
/// mid-thought keystrokes never fire it, short enough to feel like a pair
/// partner glancing over (double the 1s auto-save delay).
pub(super) const PROACTIVE_PAUSE: std::time::Duration = std::time::Duration::from_secs(2);

/// A fresh remote undo group id (#1207), unique for the process.
pub(super) fn next_remote_undo_group() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// The name this participant broadcasts on its carets: `CROFT_COLLAB_NAME`
/// when set, else the mux's user@host. Truncated here (and again at ingest
/// for remote names) so a tag can never paint a whole row.
pub(super) fn collab_display_name() -> String {
    std::env::var("CROFT_COLLAB_NAME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(crate::session_host::client_name)
        .chars()
        .take(24)
        .collect()
}

/// The stable color a participant's ghost caret wears, from a small palette
/// keyed by their id (also the join order, so the first guest is always
/// green, the second magenta, and so on).
pub(super) fn participant_color(id: u64) -> Color {
    const PALETTE: [Color; 6] = [
        Color::Rgb(0x8c, 0xc2, 0x65), // green
        Color::Rgb(0xd6, 0x6b, 0xd0), // magenta
        Color::Rgb(0x56, 0xb6, 0xc2), // cyan
        Color::Rgb(0xe0, 0x9a, 0x4e), // amber
        Color::Rgb(0x9a, 0x86, 0xfd), // purple
        Color::Rgb(0xe0, 0x6c, 0x75), // red
    ];
    PALETTE[(id % PALETTE.len() as u64) as usize]
}

/// The color a collab caret paints in: the seated navigator's carets wear
/// its fixed identity accent (the same orange as its comment boxes) so the
/// AI's presence is unmistakable; humans keep the join-order palette.
/// Identity is the seat's site ids, never its display name — names are
/// neither unique nor length-stable (truncated to 24 chars at ingest).
pub(super) fn collab_caret_color(navigator_sites: &[u64], site: u64) -> Color {
    if navigator_sites.contains(&site) {
        crate::widgets::editor::NAVIGATOR_ACCENT
    } else {
        participant_color(site)
    }
}

/// `path` relative to `repo_root` with forward slashes, as GitHub names it.
pub(super) fn repo_relative(repo_root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(repo_root).ok()?;
    Some(
        rel.components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/"),
    )
}

/// The workspace-relative key a file replicates under in a collab session
/// (docs/MULTIPLAYER.md, Phase D). None outside the workspace: only
/// workspace files are shared.
pub(super) fn collab_file_key(root: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(root)
        .ok()
        .map(|p| p.to_string_lossy().into_owned())
}

/// Parse a participants action-picker row id back into (verb, participant).
pub(super) fn parse_participant_action(id: &str) -> Option<(ParticipantVerb, u64)> {
    let (verb, id) = id.split_once(':')?;
    let id = id.parse().ok()?;
    let verb = match verb {
        "grant" => ParticipantVerb::Grant,
        "revoke" => ParticipantVerb::Revoke,
        "deny" => ParticipantVerb::Deny,
        "kick" => ParticipantVerb::Kick,
        _ => return None,
    };
    Some((verb, id))
}

/// The roster row shown for one participant: name, window size, role.
pub(super) fn participant_row(
    p: &crate::session_host::Participant,
) -> crate::widgets::list_picker::ListRow {
    let role = if p.control { "write" } else { "read-only" };
    let size = if p.cols > 0 && p.rows > 0 {
        format!("{}\u{d7}{}", p.cols, p.rows)
    } else {
        String::from("size unknown")
    };
    crate::widgets::list_picker::ListRow {
        id: p.id.to_string(),
        label: format!("{}  {}  ({})", p.name, size, role),
    }
}

/// One server's model list, as fetched for the picker.
pub(crate) struct ServerModels {
    /// The server's name in `providers.toml`; empty for the seat's own endpoint.
    pub(crate) name: String,
    pub(crate) base: String,
    pub(crate) models: Result<Vec<crate::pair::models::ModelInfo>, String>,
}

impl ServerModels {
    fn label(&self) -> &str {
        if self.name.is_empty() {
            &self.base
        } else {
            &self.name
        }
    }
}
