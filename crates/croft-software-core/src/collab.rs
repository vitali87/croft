//! Replicated text document for multiplayer Phase D (independent viewports).
//!
//! croft's shared-viewport multiplayer (src/session_host.rs) broadcasts one
//! PTY verbatim, so every participant sees the same screen. Phase D lets
//! participants edit the same buffer from independent viewports, which needs
//! one croft process per participant holding its own replica of the buffer.
//! With no central authority to serialize edits, concurrent inserts and
//! deletes must still converge to the same text on every replica: that is the
//! job of a CRDT.
//!
//! [`CollabDoc`] wraps a [`cola::Replica`] (which tracks only edit *positions*)
//! next to the canonical linear text (which croft owns, exactly as it owns the
//! editor's `Vec<String>`). A local edit returns an [`Op`] to broadcast; a
//! remote [`Op`] is integrated back into the text at the position cola resolves
//! against concurrent edits.
//!
//! This module is the whole collab layer below the app:
//! - [`CollabDoc`]: the replicated buffer, with [`text_delta_ops`] extracting
//!   ops from arbitrary text-state transitions (diff-based, so the editor
//!   needs no apply-edit chokepoint).
//! - [`byte_offset`]/[`position`]: bridge the editor's `(row, char-column)` to
//!   `CollabDoc`'s linear byte offsets, UTF-8 aware.
//! - [`Envelope`]/[`CollabMsg`] + [`relay_serve`]: the wire messages and the
//!   dumb fan-out relay over a dedicated collab socket.
//! - [`CollabChannel`] + [`CollabSession`]: a participant's connection and
//!   per-file state machine (bootstrap handshake, site allocation, backlog).
//!
//! The app side (`App::poll_collab`, src/app/mod.rs) feeds buffer text in
//! and applies the returned [`CollabEvent`]s to open tabs.

use std::io::{Read, Write};

use cola::{Deletion, Insertion, Replica};
use serde::{Deserialize, Serialize};

/// One edit to send to (or receive from) other replicas. cola's operations
/// carry position metadata but not the inserted characters, so an insert also
/// carries the literal text; a delete needs only the range metadata.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Op {
    Insert { insertion: Insertion, text: String },
    Delete { deletion: Deletion },
}

/// One text change `apply_remote` resolved against the local replica: delete
/// `deleted` bytes at `at`, then insert `inserted` at `at`. Spans are emitted
/// in application order, each relative to the text after every earlier span
/// in the same batch was applied, so a consumer replays them sequentially
/// (the editor wiring converts each to line coordinates via [`position`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedSpan {
    pub at: usize,
    pub deleted: usize,
    pub inserted: String,
}

/// A replicated text buffer: the canonical text plus the cola replica that
/// resolves concurrent edits into a convergent order.
pub struct CollabDoc {
    replica: Replica,
    text: String,
    /// Bumped on every text mutation (local or integrated remote). The
    /// editor wiring pins each buffer of a live file to the generation it
    /// last synced at, so a buffer created after the file went live (a
    /// split duplicate loaded from stale disk text) is detectable and gets
    /// seeded from the replica instead of poisoning the session.
    text_gen: u64,
    /// Literal text of insertions cola backlogged (its backlog keeps only
    /// position metadata), keyed by the run's identity so the drain can
    /// splice the right characters back in. An entry for a duplicate
    /// delivery is never drained; the transport delivers each op once, so
    /// that leak never materializes.
    pending_insert_texts: std::collections::HashMap<(u64, usize), String>,
    /// Which shared document this replica belongs to (#1382): the owner
    /// mints one per document and every op, caret and stream state carries
    /// it, so a message for a document that was renamed lands on it under
    /// its new path, and one for a document whose path another file took
    /// over never lands on that file. 0 = not known (an older owner).
    instance: u64,
}

/// Identity of an insertion's text run: who inserted it and where the run
/// starts on that author's own timeline. Stable between the op arriving
/// (unmergeable) and the backlog yielding it (ready).
fn insert_key(text: &cola::Text) -> (u64, usize) {
    (text.inserted_by(), text.temporal_range().start)
}

impl CollabDoc {
    /// A fresh document with `id` as this replica's identity and `initial` as
    /// its starting contents. Every replica of the same document must start
    /// from the same text (bootstrap it once, then exchange [`Op`]s).
    pub fn new(id: u64, initial: &str) -> Self {
        Self {
            replica: Replica::new(id, initial.len()),
            text: initial.to_string(),
            text_gen: 1,
            pending_insert_texts: std::collections::HashMap::new(),
            instance: 0,
        }
    }

    /// This replica as one of shared document `instance` (see the field).
    pub fn with_instance(mut self, instance: u64) -> Self {
        self.instance = instance;
        self
    }

    /// Which shared document this replica belongs to; 0 when not known.
    pub fn instance(&self) -> u64 {
        self.instance
    }

    /// A second replica of this document for a new peer `id`, sharing the
    /// current contents and edit history so their future ops integrate.
    /// In-process only: production peers join over [`Self::from_snapshot`];
    /// the convergence tests bootstrap through this.
    #[allow(dead_code)]
    pub fn fork(&self, id: u64) -> Self {
        Self {
            replica: self.replica.fork(id),
            text: self.text.clone(),
            text_gen: 1,
            pending_insert_texts: self.pending_insert_texts.clone(),
            instance: self.instance,
        }
    }

    /// The replica's edit history in cola's compact binary format, sent in a
    /// [`CollabMsg::SnapshotReply`] next to the canonical text so a joining
    /// peer's future ops integrate against the same history.
    pub fn encode(&self) -> Vec<u8> {
        self.replica.encode().as_bytes().to_vec()
    }

    /// Rebuild a document from a snapshot (`text` + [`encode`](Self::encode)d
    /// history) under a fresh site `id` — the joining side of bootstrap.
    /// Fails on corrupt bytes or a cola protocol mismatch between peers.
    pub fn from_snapshot(id: u64, text: &str, encoded: &[u8]) -> anyhow::Result<Self> {
        let replica = Replica::decode(id, &cola::EncodedReplica::from_bytes(encoded))?;
        Ok(Self {
            replica,
            text: text.to_string(),
            text_gen: 1,
            pending_insert_texts: std::collections::HashMap::new(),
            instance: 0,
        })
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    /// The current text generation (see the field doc).
    pub fn text_gen(&self) -> u64 {
        self.text_gen
    }

    /// This replica's site id (unique per participant per document).
    pub fn site_id(&self) -> u64 {
        self.replica.id()
    }

    /// Apply a local insertion at byte offset `at` and return the op to
    /// broadcast to the other replicas.
    pub fn local_insert(&mut self, at: usize, s: &str) -> Op {
        self.text_gen += 1;
        self.text.insert_str(at, s);
        let insertion = self.replica.inserted(at, s.len());
        Op::Insert {
            insertion,
            text: s.to_string(),
        }
    }

    /// Apply a local deletion of byte range `at..at+len` and return the op.
    pub fn local_delete(&mut self, at: usize, len: usize) -> Op {
        self.text_gen += 1;
        let deletion = self.replica.deleted(at..at + len);
        self.text.replace_range(at..at + len, "");
        Op::Delete { deletion }
    }

    /// Integrate an op from another replica into this document's text at the
    /// position cola resolves against any concurrent local edits, returning
    /// the text changes it caused (see [`ResolvedSpan`] for the replay
    /// contract). An op whose causal context has not arrived yet integrates
    /// to nothing now — cola backlogs its position metadata, this document
    /// stashes its text — and the drain after any later op that supplies the
    /// context applies it, so out-of-order delivery never diverges replicas.
    pub fn apply_remote(&mut self, op: &Op) -> Vec<ResolvedSpan> {
        let mut spans = Vec::new();
        match op {
            Op::Insert { insertion, text } => {
                match self.replica.integrate_insertion(insertion) {
                    Some(offset) => {
                        self.text.insert_str(offset, text);
                        spans.push(ResolvedSpan {
                            at: offset,
                            deleted: 0,
                            inserted: text.clone(),
                        });
                    }
                    None => {
                        // Backlogged (or a duplicate; see the field docs).
                        self.pending_insert_texts
                            .insert(insert_key(insertion.text()), text.clone());
                    }
                }
            }
            Op::Delete { deletion } => {
                let ranges = self.replica.integrate_deletion(deletion);
                self.splice_deletion_ranges(ranges, &mut spans);
            }
        }
        self.drain_backlog(&mut spans);
        if !spans.is_empty() {
            self.text_gen += 1;
        }
        spans
    }

    /// Splice one integrated deletion's ranges out of the text. The ranges
    /// come back ascending and non-overlapping, all relative to the text
    /// before any of them is applied, so splicing back-to-front keeps every
    /// offset valid — and the emitted spans, in that same order, still honor
    /// the sequential replay contract (removing a later range never shifts
    /// an earlier one).
    fn splice_deletion_ranges(
        &mut self,
        mut ranges: Vec<std::ops::Range<usize>>,
        spans: &mut Vec<ResolvedSpan>,
    ) {
        ranges.sort_by_key(|r| std::cmp::Reverse(r.start));
        for range in ranges {
            spans.push(ResolvedSpan {
                at: range.start,
                deleted: range.len(),
                inserted: String::new(),
            });
            self.text.replace_range(range, "");
        }
    }

    /// Apply every backlogged op that became ready. cola's backlog iterators
    /// merge as they yield; each yielded offset is relative to the text with
    /// all earlier yields applied, which is exactly how the text is updated.
    /// Insertions loop to a fixed point because an insertion's anchor can sit
    /// inside another author's run, so one merge can unlock an author's queue
    /// the same iterator pass already skipped. Deletions then drain once:
    /// merging a deletion never unlocks anything (it advances no version map
    /// and removes no anchors).
    fn drain_backlog(&mut self, spans: &mut Vec<ResolvedSpan>) {
        loop {
            let ready: Vec<(cola::Text, usize)> = self.replica.backlogged_insertions().collect();
            if ready.is_empty() {
                break;
            }
            for (run, offset) in ready {
                let inserted = match self.pending_insert_texts.remove(&insert_key(&run)) {
                    Some(s) => s,
                    None => {
                        // Only reachable when a snapshot's encoded history
                        // carried a backlog (the stash does not travel with
                        // it). Splice in placeholder spaces so text offsets
                        // stay aligned with the replica instead of corrupting
                        // every later edit; the characters are wrong until
                        // the owner's next resync.
                        debug_assert!(false, "backlogged insertion with no stashed text");
                        " ".repeat(run.temporal_range().len())
                    }
                };
                self.text.insert_str(offset, &inserted);
                spans.push(ResolvedSpan {
                    at: offset,
                    deleted: 0,
                    inserted,
                });
            }
        }
        let ready: Vec<Vec<std::ops::Range<usize>>> = self.replica.backlogged_deletions().collect();
        for ranges in ready {
            self.splice_deletion_ranges(ranges, spans);
        }
    }
}

/// Diff `doc`'s current text against `new` and apply the difference as local
/// ops, returned for broadcast. This is the op-extraction path for the live
/// editor (slice 4): croft's editor has no single apply-edit chokepoint (~46
/// scattered mutation sites), so instead of threading positional deltas
/// through every one, each shared file diffs its last-synced text against the
/// current buffer whenever its edit seq advances. Multi-cursor edits, paste,
/// undo, and wholesale reloads all reduce to a text-state transition here.
pub fn text_delta_ops(doc: &mut CollabDoc, new: &str) -> Vec<Op> {
    use similar::{ChangeTag, TextDiff};
    let old = doc.text().to_string();
    // A timed-out diff yields a coarser but still valid edit script, bounding
    // the cost of reload-sized changes on the interactive tick.
    let diff = TextDiff::configure()
        .timeout(std::time::Duration::from_millis(200))
        .diff_chars(old.as_str(), new);
    let mut ops = Vec::new();
    let mut cursor = 0usize; // byte offset into doc's evolving text
    let mut del = 0usize; // bytes of a pending delete run
    let mut ins = String::new(); // text of a pending insert run
    let mut flush = |doc: &mut CollabDoc, cursor: &mut usize, del: &mut usize, ins: &mut String| {
        if *del > 0 {
            ops.push(doc.local_delete(*cursor, *del));
            *del = 0;
        }
        if !ins.is_empty() {
            ops.push(doc.local_insert(*cursor, ins));
            *cursor += ins.len();
            ins.clear();
        }
    };
    for change in diff.iter_all_changes() {
        let bytes = change.value().len();
        match change.tag() {
            ChangeTag::Equal => {
                flush(doc, &mut cursor, &mut del, &mut ins);
                cursor += bytes;
            }
            ChangeTag::Delete => del += bytes,
            ChangeTag::Insert => ins.push_str(change.value()),
        }
    }
    flush(doc, &mut cursor, &mut del, &mut ins);
    debug_assert_eq!(doc.text(), new);
    ops
}

/// Three-way merge of a shared file after an offline gap: `base` is the last
/// text every participant agreed on (harvested when the link died), `ours`
/// the local buffer that diverged offline, `theirs` the owner's bootstrap
/// snapshot (which may carry edits made during the outage). Line-level
/// hunks against `base` from both sides are combined; where they touch the
/// same lines, ours wins — the offline buffer is the only home of that work,
/// while the owner's side of a genuine conflict still lives in its replicas'
/// history. Replaying `ours` wholesale instead read every owner edit made
/// during the outage as a deletion.
pub fn merge_offline_texts(base: &str, ours: &str, theirs: &str) -> String {
    use similar::{ChangeTag, TextDiff};
    /// A run of changed base lines: half-open line range + replacement
    /// lines; a pure insertion has start == end.
    type Hunk = (usize, usize, Vec<String>);
    if base == theirs {
        return ours.to_string(); // nothing happened on their side
    }
    if base == ours {
        return theirs.to_string(); // nothing happened here
    }

    // Line hunks against base.
    fn hunks(base_lines: &[&str], derived_lines: &[&str]) -> Vec<Hunk> {
        let diff = TextDiff::from_slices(base_lines, derived_lines);
        let mut out: Vec<Hunk> = Vec::new();
        let mut cur: Option<Hunk> = None;
        let mut old_pos = 0usize;
        for change in diff.iter_all_changes() {
            match change.tag() {
                ChangeTag::Equal => {
                    if let Some(h) = cur.take() {
                        out.push(h);
                    }
                    old_pos += 1;
                }
                ChangeTag::Delete => {
                    match &mut cur {
                        Some(h) => h.1 = old_pos + 1,
                        None => cur = Some((old_pos, old_pos + 1, Vec::new())),
                    }
                    old_pos += 1;
                }
                ChangeTag::Insert => {
                    let line = change.value().to_string();
                    match &mut cur {
                        Some(h) => h.2.push(line),
                        None => cur = Some((old_pos, old_pos, vec![line])),
                    }
                }
            }
        }
        if let Some(h) = cur.take() {
            out.push(h);
        }
        out
    }

    let base_lines: Vec<&str> = base.split('\n').collect();
    let ours_hunks = hunks(&base_lines, &ours.split('\n').collect::<Vec<_>>());
    let theirs_hunks = hunks(&base_lines, &theirs.split('\n').collect::<Vec<_>>());

    // Two hunks conflict when their base ranges genuinely intersect, or when
    // both are insertions at the same point (no order between them exists).
    // An insertion merely TOUCHING the other side's replacement at its start
    // offset is not a conflict: both survive, ours-first at the boundary.
    let conflicts =
        |a: &Hunk, b: &Hunk| (a.0 < b.1 && b.0 < a.1) || (a.0 == b.0 && a.0 == a.1 && b.0 == b.1);
    let mut chosen: Vec<(&Hunk, bool)> = ours_hunks.iter().map(|h| (h, true)).collect();
    for th in &theirs_hunks {
        if !ours_hunks.iter().any(|oh| conflicts(oh, th)) {
            chosen.push((th, false));
        }
    }
    // Ours-first at equal starts, so an offline insertion lands before a
    // same-point owner replacement; either order is textually valid.
    chosen.sort_by_key(|(h, is_ours)| (h.0, !*is_ours));

    let mut out: Vec<String> = Vec::new();
    let mut pos = 0usize;
    for (h, _) in chosen {
        while pos < h.0 {
            out.push(base_lines[pos].to_string());
            pos += 1;
        }
        out.extend(h.2.iter().cloned());
        pos = pos.max(h.1);
    }
    while pos < base_lines.len() {
        out.push(base_lines[pos].to_string());
        pos += 1;
    }
    out.join("\n")
}

/// Byte offset of the char-indexed position `(row, col)` within the text
/// formed by joining `lines` with `'\n'` — the linear coordinate CollabDoc and
/// cola operate in. croft's editor addresses the buffer as `(row, char-column)`
/// (`cursor_col` is a char index throughout src/widgets/editor.rs); cola
/// addresses it as one byte offset. The editor wiring only converts the other
/// way ([`position`]; extraction is diff-based); this direction anchors the
/// `croft pair` edit fences (src/pair.rs, `range_bytes`), whose coordinates
/// arrive as char positions.
pub fn byte_offset(lines: &[String], row: usize, col: usize) -> usize {
    let mut offset = 0;
    for line in lines.iter().take(row) {
        offset += line.len() + 1; // +1 for the '\n' separator
    }
    if let Some(line) = lines.get(row) {
        offset += line
            .char_indices()
            .nth(col)
            .map(|(b, _)| b)
            .unwrap_or(line.len());
    }
    offset
}

/// Inverse of [`byte_offset`]: the `(row, char-column)` of a byte `offset`.
/// `offset` is assumed char-aligned (every offset cola or [`byte_offset`]
/// produces is); a mid-char offset would clamp at the enclosing char boundary
/// via `chars().count()`. Past-the-end clamps to the end of the last line.
pub fn position(lines: &[String], offset: usize) -> (usize, usize) {
    let mut remaining = offset;
    for (row, line) in lines.iter().enumerate() {
        let line_bytes = line.len();
        if remaining <= line_bytes {
            let end = line
                .char_indices()
                .map(|(b, _)| b)
                .chain(std::iter::once(line_bytes))
                .take_while(|&b| b <= remaining)
                .count()
                .saturating_sub(1);
            return (row, end);
        }
        remaining -= line_bytes + 1; // consume the line and its '\n'
    }
    let row = lines.len().saturating_sub(1);
    let col = lines.get(row).map(|l| l.chars().count()).unwrap_or(0);
    (row, col)
}

/// A per-file, per-site edit on the wire: which file (a workspace-relative
/// key), which participant produced it, and the op. Peers route it to their
/// `CollabDoc` for that file and integrate.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Envelope {
    pub file: String,
    pub site: u64,
    pub op: Op,
    /// The document's [`CollabDoc::instance`] (#1382); 0 from a peer that
    /// predates it, whose ops are routed by `file` alone.
    #[serde(default)]
    pub doc: u64,
}

impl Envelope {
    /// Serialize into one framed message for the collab socket, reusing the
    /// session-host wire framing (`[type][len][payload]`). Production sends
    /// [`CollabMsg::Op`] (via [`CollabMsg::encode`]); the transport tests
    /// drive the relay with bare envelopes.
    #[allow(dead_code)]
    pub fn encode(&self) -> Vec<u8> {
        let json = serde_json::to_vec(self).unwrap_or_default();
        crate::session_host::encode_bytes_frame(&json)
    }
}

fn default_true() -> bool {
    true
}

/// When a participant set a file's `final_newline` flag (#1098): a Lamport
/// version and the setter's site id, compared as a pair. Every participant
/// keeps the value with the highest stamp, so concurrent changes settle on
/// the same winner everywhere whatever order the relay delivers them in.
/// Site ids are unique per participant, so two stamps never tie.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MetaStamp {
    pub version: u64,
    pub site: u64,
}

/// Everything the collab socket carries: edit ops plus the bootstrap
/// handshake. The relay stays a dumb fan-out (every message is a
/// `Frame::Bytes` broadcast to the other participants); peers filter by
/// `file` and, for snapshots, by `nonce` — only the save owner answers a
/// [`SnapshotRequest`], so a request never draws competing replies.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum CollabMsg {
    Op(Envelope),
    /// A joining peer (or one opening a file already shared) asks for the
    /// document's current state; `nonce` pairs the reply to this request.
    SnapshotRequest {
        file: String,
        nonce: u64,
    },
    /// The owner's atomic answer: the canonical text, the encoded replica
    /// history it corresponds to, and the site id the owner allocated for
    /// the joiner (site ids must be unique per participant; the owner is
    /// the single allocator, so ids never collide).
    SnapshotReply {
        file: String,
        nonce: u64,
        assigned_site: u64,
        text: String,
        replica: Vec<u8>,
        /// The document's [`CollabDoc::instance`] (#1382); 0 from an owner
        /// that predates it.
        #[serde(default)]
        doc: u64,
        /// Whether the owner's buffer writes an implicit final newline outside
        /// its line-joined `text` (#1098). Defaults to `true` for older owners.
        #[serde(default = "default_true")]
        final_newline: bool,
        /// When `final_newline` was last set, so a `DocMeta` the joiner saw
        /// while bootstrapping wins only when it is newer (#1098).
        #[serde(default)]
        final_newline_stamp: MetaStamp,
    },
    /// A participant's `final_newline` flag for `file` changed while live
    /// (owner reload/undo/formatter, or an agent replacing with a single
    /// newline, #1098). Receivers keep it only when `stamp` is newer than
    /// the one they hold. Older peers drop this variant in `drain`.
    DocMeta {
        file: String,
        final_newline: bool,
        stamp: MetaStamp,
        /// Live document identity, including across renames.
        #[serde(default)]
        doc: u64,
    },
    /// A participant's caret moved: peers with the file open paint it as a
    /// ghost caret in that participant's color, with a name tag while it
    /// moves. `name` defaults empty so a 0.1.632 peer's carets still parse
    /// (site ids are per-file, so identity has to ride the wire).
    Caret {
        file: String,
        site: u64,
        row: usize,
        col: usize,
        #[serde(default)]
        name: String,
        /// The document's [`CollabDoc::instance`] (#1382); 0 when unknown.
        #[serde(default)]
        doc: u64,
    },
    /// An AI pilot's token stream into `file` started (`active`) or ended
    /// (finished, cancelled, or reverted). Peers surface the state (badge,
    /// stop button) while active. `site` is the pilot's site id in `file`
    /// when the doc is live, 0 before bootstrap — identity is `name`, same
    /// as carets. 0.1.633 peers drop this variant in `drain`.
    StreamState {
        site: u64,
        name: String,
        file: String,
        active: bool,
        /// The document's [`CollabDoc::instance`] (#1382); 0 before the
        /// file is live, or from a peer that predates it.
        #[serde(default)]
        doc: u64,
    },
    /// Any participant asks the streaming pilot to stop and revert. Bare by
    /// design: at most one stream runs per relay (one pilot seat), so there
    /// is nothing to address.
    StreamCancel {},
    /// A sticky note (#367) was added or changed. Peers keep the newest
    /// revision of each note; older peers drop the variant in `drain`.
    Note {
        note: crate::sticky_notes::Note,
    },
    /// A joiner asks the owner for every note in the workspace.
    NotesRequest {},
    /// The owner's heartbeat (#1147), every [`OWNER_HEARTBEAT`]: guests that
    /// stop hearing it for [`OWNER_GONE_AFTER`] treat the owner as gone.
    /// Older peers drop the variant in `drain`, and a guest that never
    /// heard one never decides an owner left.
    OwnerHere {},
    /// The owner is quitting (#1147): guests stop deferring saves to it.
    OwnerLeft {},
    /// The owner renamed or moved a file or folder (`from` -> `to`,
    /// workspace-relative POSIX keys) (#1382). Peers re-key matching docs and
    /// retarget open tabs so edits keep flowing without dropping. Older peers
    /// drop this variant in `drain`.
    Renamed {
        from: String,
        to: String,
    },
}

impl CollabMsg {
    /// Serialize into one framed message for the collab socket, same framing
    /// as [`Envelope::encode`].
    pub fn encode(&self) -> Vec<u8> {
        let json = serde_json::to_vec(self).unwrap_or_default();
        crate::session_host::encode_bytes_frame(&json)
    }
}

/// How long an empty collab relay waits before unlinking its socket and
/// exiting (#1099). Long enough that a quick reattach or reconnect reuses the
/// relay without a respawn round-trip, short enough that finished workspaces
/// do not accumulate lingering relay processes.
const RELAY_IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// How often the relay checks whether its executable on disk has been replaced
/// (#1099). Once replaced, an idle relay exits promptly and a busy relay exits
/// as soon as its last participant disconnects.
const RELAY_BINARY_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(5);

/// Grace period when a zero-byte liveness probe hits an already-stale relay
/// while it has no other peers, so a caller that `ensure_relay` just told
/// "alive" can still connect instead of racing into an unlinked socket.
const RELAY_STALE_PROBE_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// How long a zero-byte connection may last and still count as a liveness
/// probe rather than an idle participant.
const RELAY_PROBE_MAX_LIFE: std::time::Duration = std::time::Duration::from_millis(250);

/// `(dev, ino)` identity of the file currently at `path`, matching
/// `session_host::swap::image_identity`. An updated install replaces the
/// binary via rename, moving the inode.
fn path_identity(path: &std::path::Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.dev(), meta.ino()))
}

struct RelayConfig {
    idle_timeout: std::time::Duration,
    binary_check_interval: std::time::Duration,
    stale_probe_grace: std::time::Duration,
    binary_watch: Option<(std::path::PathBuf, (u64, u64))>,
}

struct RelayState {
    clients: Vec<Peer>,
    /// When the relay last became empty (`Some` at startup and whenever the
    /// last peer disconnects; `None` while at least one peer is connected).
    empty_since: Option<std::time::Instant>,
    /// True once the relay's binary on disk has been replaced.
    binary_stale: bool,
    /// Keep the latest probe's grace even if a participant remains
    /// connected at the instant that probe disconnects.
    probe_until: Option<std::time::Instant>,
}

/// Fan each participant's [`Envelope`] frames out to the *other* participants.
/// A dumb multiplexer, exactly like the PTY broadcast: `cola` makes ordering
/// the client's job, so the relay never inspects an op. Exits and unlinks its
/// socket once idle for [`RELAY_IDLE_TIMEOUT`] with no connected peers, or as
/// soon as it is empty after its binary on disk is replaced (#1099). One
/// thread per client. Distinct socket from the PTY mux (`<hash>.collab.sock`),
/// so it never carries terminal bytes.
pub fn relay_serve(socket: &std::path::Path) -> anyhow::Result<()> {
    let binary_watch = std::env::current_exe()
        .ok()
        .and_then(|exe| path_identity(&exe).map(|id| (exe, id)));
    relay_serve_with(
        socket,
        RelayConfig {
            idle_timeout: RELAY_IDLE_TIMEOUT,
            binary_check_interval: RELAY_BINARY_CHECK_INTERVAL,
            stale_probe_grace: RELAY_STALE_PROBE_GRACE,
            binary_watch,
        },
    )
}

/// Core accept/idle loop for [`relay_serve`], parameterized so unit tests can
/// exercise short idle timeouts and synthetic binary replacements without
/// sleeping for a minute.
fn relay_serve_with(socket: &std::path::Path, config: RelayConfig) -> anyhow::Result<()> {
    use std::os::unix::io::AsRawFd;
    // Attach-or-create: a live relay already owns the socket; binding over
    // it would strand that relay's connected clients mid-session. The
    // liveness check here is only a fast path - creation itself (stale-file
    // removal included) is serialized inside the binder, so two creators
    // racing past this line cannot both publish: the loser is told the
    // winner is alive and attaches, which is exactly these semantics.
    if crate::session::is_alive(socket) {
        return Ok(());
    }
    if let Some(dir) = socket.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut listener = match crate::session::bind_socket_0600(socket) {
        Ok(l) => Some(l),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    let socket_id = path_identity(socket);
    listener
        .as_ref()
        .expect("bound above")
        .set_nonblocking(true)?;

    let (mut wake_rx, wake_tx) = std::os::unix::net::UnixStream::pair()?;
    wake_rx.set_nonblocking(true)?;
    wake_tx.set_nonblocking(true)?;
    let wake_tx = std::sync::Arc::new(wake_tx);

    let state = std::sync::Arc::new(std::sync::Mutex::new(RelayState {
        clients: Vec::new(),
        empty_since: Some(std::time::Instant::now()),
        binary_stale: false,
        probe_until: None,
    }));

    let mut last_check = std::time::Instant::now();
    let mut missing_binary_checks: u8 = 0;
    let mut woke = false;
    let mut drain_buf = [0u8; 64];

    loop {
        // Admit every ready connection before considering shutdown so a peer
        // already in the accept queue is never dropped on an idle boundary.
        let mut accepted_any = false;
        while let Some(l) = listener.as_ref() {
            match l.accept() {
                Ok((stream, _)) => {
                    accepted_any = true;
                    admit_relay_peer(stream, &state, &wake_tx, config.stale_probe_grace);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::ConnectionReset
                    ) =>
                {
                    accepted_any = true;
                    let mut st = state.lock().unwrap();
                    if st.clients.is_empty() {
                        st.empty_since = Some(std::time::Instant::now());
                        st.probe_until = Some(std::time::Instant::now() + config.stale_probe_grace);
                    }
                    continue;
                }
                Err(_) => {
                    // A transient resource limit must not drop every
                    // established participant or spin on a ready backlog.
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    break;
                }
            }
        }
        if accepted_any {
            continue;
        }

        // Check whether our executable was replaced or our socket file vanished
        // periodically and whenever the last peer just disconnected.
        let mut socket_gone = false;
        if woke || last_check.elapsed() >= config.binary_check_interval {
            woke = false;
            last_check = std::time::Instant::now();
            if let Some((ref exe, start_id)) = config.binary_watch {
                match path_identity(exe) {
                    Some(now) if now != start_id => {
                        state.lock().unwrap().binary_stale = true;
                        missing_binary_checks = 0;
                    }
                    Some(_) => {
                        missing_binary_checks = 0;
                    }
                    None => {
                        // Treat a watched executable that stays unlinked across
                        // consecutive checks as stale (avoiding false positives
                        // from a single transient unlink during atomic install).
                        missing_binary_checks = missing_binary_checks.saturating_add(1);
                        if missing_binary_checks >= 2 {
                            state.lock().unwrap().binary_stale = true;
                        }
                    }
                }
            }
            if let Some(id) = socket_id
                && path_identity(socket) != Some(id)
            {
                socket_gone = true;
            }
        }

        let (should_exit, wait_for) = {
            let st = state.lock().unwrap();
            if st.clients.is_empty() {
                if socket_gone {
                    (true, std::time::Duration::ZERO)
                } else {
                    let grace = if st.binary_stale {
                        st.probe_until
                            .zip(st.empty_since)
                            .map(|(until, empty)| until.saturating_duration_since(empty))
                            .unwrap_or_default()
                    } else {
                        config.idle_timeout
                    };
                    let elapsed = st
                        .empty_since
                        .map(|t| t.elapsed())
                        .unwrap_or(std::time::Duration::ZERO);
                    if elapsed >= grace {
                        (true, std::time::Duration::ZERO)
                    } else {
                        let until_idle = grace.saturating_sub(elapsed);
                        let until_check = config
                            .binary_check_interval
                            .saturating_sub(last_check.elapsed());
                        (false, until_idle.min(until_check))
                    }
                }
            } else {
                let until_check = config
                    .binary_check_interval
                    .saturating_sub(last_check.elapsed());
                (false, until_check)
            }
        };

        if should_exit
            && try_shutdown_relay(
                socket,
                socket_id,
                &mut listener,
                &state,
                &wake_tx,
                config.stale_probe_grace,
            )
        {
            return Ok(());
        }

        let Some(l) = listener.as_ref() else {
            return Ok(());
        };
        let timeout_ms = wait_for.as_millis().clamp(1, libc::c_int::MAX as u128) as libc::c_int;
        let mut fds = [
            libc::pollfd {
                fd: l.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_rx.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: `fds` points to 2 valid initialized `pollfd` structs.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
        if rc < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return Ok(());
        }
        while matches!(wake_rx.read(&mut drain_buf), Ok(n) if n > 0) {
            woke = true;
        }
    }
}

/// Register one accepted stream with `state` and spawn its forwarding thread.
fn admit_relay_peer(
    stream: std::os::unix::net::UnixStream,
    state: &std::sync::Arc<std::sync::Mutex<RelayState>>,
    wake_tx: &std::sync::Arc<std::os::unix::net::UnixStream>,
    stale_probe_grace: std::time::Duration,
) {
    // On BSD/macOS an accepted stream inherits `O_NONBLOCK` from a non-blocking
    // listener; reset it to blocking so `relay_client` reads block cleanly and
    // respects `RELAY_WRITE_TIMEOUT`.
    let cloned = stream.set_nonblocking(false).ok().and_then(|()| {
        // Bounded writes: forwarding holds the global client mutex, so one
        // peer that stops draining (SIGSTOPped, wedged mid-write) used to
        // block its writer forever — starving every other peer AND their
        // reader threads queued on the same mutex, a cross-process
        // deadlock. A write that cannot complete inside the timeout fails,
        // and the failed peer is dropped (see relay_client). Setting the
        // timeout itself fails with EINVAL on macOS when the peer already
        // hung up (the liveness probe connects and drops instantly) — such
        // a socket cannot block a write, so serve it rather than let one
        // dead accept kill the loop for every later peer.
        let _ = stream.set_write_timeout(Some(RELAY_WRITE_TIMEOUT));
        stream.try_clone().ok()
    });
    let Some(cloned) = cloned else {
        // Even if the peer vanished before we could spawn its thread (e.g. a
        // fleeting `is_alive` probe), refresh the idle grace when empty so a
        // caller that just observed "alive" still has time to connect.
        let mut st = state.lock().unwrap();
        if st.clients.is_empty() {
            st.empty_since = Some(std::time::Instant::now());
            st.probe_until = Some(std::time::Instant::now() + stale_probe_grace);
        }
        return;
    };
    let tx = std::sync::Arc::new(std::sync::Mutex::new(cloned));
    {
        let mut st = state.lock().unwrap();
        st.clients.push(std::sync::Arc::clone(&tx));
        st.empty_since = None;
    }
    let state = std::sync::Arc::clone(state);
    let wake_tx = std::sync::Arc::clone(wake_tx);
    std::thread::spawn(move || relay_client(stream, &tx, &state, &wake_tx, stale_probe_grace));
}

/// Atomically unlink `socket` and close `listener` under the same `bind.lock`
/// that `session::bind_socket_0600` uses, aborting if a peer arrived in the
/// accept backlog while we were entering shutdown (#1099).
fn try_shutdown_relay(
    socket: &std::path::Path,
    socket_id: Option<(u64, u64)>,
    listener: &mut Option<std::os::unix::net::UnixListener>,
    state: &std::sync::Arc<std::sync::Mutex<RelayState>>,
    wake_tx: &std::sync::Arc<std::os::unix::net::UnixStream>,
    stale_probe_grace: std::time::Duration,
) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;

    // Acquire the binder lock if the socket directory still exists, so we
    // never race a competing `bind_socket_0600` and unlink a successor's
    // freshly published socket.
    let _lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(socket.with_extension("bind.lock"))
        .ok()
        .and_then(|file| {
            // SAFETY: `file` is a valid open descriptor owned by this scope.
            (unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0).then_some(file)
        });

    if let Some(l) = listener.as_ref() {
        loop {
            match l.accept() {
                Ok((stream, _)) => {
                    admit_relay_peer(stream, state, wake_tx, stale_probe_grace);
                    return false;
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::ConnectionAborted | std::io::ErrorKind::ConnectionReset
                    ) =>
                {
                    let mut st = state.lock().unwrap();
                    if st.clients.is_empty() {
                        st.empty_since = Some(std::time::Instant::now());
                        st.probe_until = Some(std::time::Instant::now() + stale_probe_grace);
                    }
                    return false;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(_) => return false,
            }
        }
    }
    if !state.lock().unwrap().clients.is_empty() {
        return false;
    }
    if socket_id.is_some_and(|id| path_identity(socket) == Some(id)) {
        let _ = std::fs::remove_file(socket);
    }
    // Drop the listener while still holding `bind.lock` so the socket is both
    // unlinked and closed before any successor probes or binds.
    let _ = listener.take();
    true
}

/// The argv (after the croft binary itself) that serves a relay on `socket`.
/// Pure so it can be unit-tested.
fn detached_relay_argv(socket: &std::path::Path) -> Vec<String> {
    vec![
        String::from("collab-relay"),
        String::from("--socket"),
        socket.to_string_lossy().into_owned(),
    ]
}

/// Probe whether a relay is alive on `socket`, coordinated with
/// `try_shutdown_relay` and `session::bind_socket_0600` via a shared lock on
/// `bind.lock` (#1099). Because shutdown holds an exclusive lock across its
/// final `accept()` drain, socket unlink, and listener drop, a probe cannot
/// slip in between the drain and the unlink: either the probe runs first (so
/// shutdown observes the queued connection and aborts exit) or shutdown runs
/// first (so the probe sees the socket gone and `ensure_relay` spawns a fresh
/// relay).
///
/// The probe never waits for the lock: `croft attach --solo` runs it before
/// the first frame and the navigator host on the UI tick, and a holder that
/// stalls would freeze either one. An exclusive holder is a relay binding or
/// shutting down, so no live relay can be vouched for yet: the answer is "not
/// alive", and `ensure_relay`'s spawn path settles it, since the spawned
/// relay's binder waits for the lock in its own process and then binds or
/// finds the survivor alive.
fn probe_relay_alive(socket: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        let lock = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(socket.with_extension("bind.lock"))
            .ok();
        // Held until the probe's connect is done; a lock that cannot be
        // taken for any other reason (no lock support) probes unlocked, as
        // before the lock existed.
        let _shared = match lock {
            Some(file) => {
                // SAFETY: `file` is a valid open descriptor owned by this scope.
                if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0 {
                    Some(file)
                } else if std::io::Error::last_os_error().raw_os_error() == Some(libc::EWOULDBLOCK)
                {
                    return false;
                } else {
                    None
                }
            }
            None => None,
        };
        // A full accept queue must never block connect under LOCK_SH.
        // The relay needs LOCK_EX before the final queue drain.
        let attempt = || -> std::io::Result<()> {
            let address = socket2::SockAddr::unix(socket)?;
            let probe = socket2::Socket::new(socket2::Domain::UNIX, socket2::Type::STREAM, None)?;
            probe.set_nonblocking(true)?;
            probe.connect(&address)
        };
        match attempt() {
            Ok(()) => true,
            Err(e) => matches!(
                e.raw_os_error(),
                Some(libc::EMFILE | libc::ENFILE | libc::EAGAIN | libc::ENOMEM | libc::EINPROGRESS)
            ),
        }
    }
    #[cfg(not(unix))]
    {
        crate::session::is_alive(socket)
    }
}

thread_local! {
    // The local attach command hands readiness to the UI on this thread.
    static SOLO_RELAY: std::cell::Cell<Option<crate::jobs::Job<anyhow::Result<()>>>> =
        const { std::cell::Cell::new(None) };
}

/// Start a local guest relay without delaying terminal initialization.
pub fn prepare_solo_relay(socket: std::path::PathBuf) -> std::io::Result<()> {
    let job = crate::jobs::Job::spawn("solo-relay", crate::jobs::Start::Now, move || {
        ensure_relay(&socket)
    })?;
    SOLO_RELAY.set(Some(job));
    Ok(())
}

/// Pending until the attach worker is done. Other collaboration launches
/// have no worker and connect through the usual lazy path.
pub fn solo_relay_ready() -> anyhow::Result<bool> {
    let Some(job) = SOLO_RELAY.take() else {
        return Ok(true);
    };
    match job.poll() {
        crate::jobs::Poll::Pending => {
            SOLO_RELAY.set(Some(job));
            Ok(false)
        }
        crate::jobs::Poll::Done(result) => result.map(|()| true),
        crate::jobs::Poll::Died => anyhow::bail!("relay startup worker stopped"),
    }
}

/// Ensure a relay is serving `socket`: done if one is alive, otherwise spawn
/// one detached (same null-stdio + setsid pattern as
/// `session_host::spawn_detached_server`, so it outlives this participant's
/// terminal) and wait for it to bind.
pub fn ensure_relay(socket: &std::path::Path) -> anyhow::Result<()> {
    use anyhow::Context;
    if probe_relay_alive(socket) {
        return Ok(());
    }
    let exe = std::env::current_exe().context("resolving croft binary path")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.args(detached_relay_argv(socket));
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(unix)]
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    cmd.spawn().context("spawning collab relay")?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !probe_relay_alive(socket) {
        if std::time::Instant::now() > deadline {
            anyhow::bail!("collab relay did not start on {}", socket.display());
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    Ok(())
}

/// Which side of the collab session this process is (see docs/MULTIPLAYER.md):
/// the owner is the mux's inner croft — it answers bootstrap requests,
/// allocates site ids, and is the only participant that writes shared files
/// to disk; guests are the solo-viewport processes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CollabRole {
    Owner,
    Guest,
}

/// This process's handle on the collab relay: a non-blocking framed stream
/// of [`CollabMsg`]s, mirroring `session_host::InnerChannel` (the launch
/// side puts the socket and role in the environment; the app connects).
pub struct CollabChannel {
    stream: std::os::unix::net::UnixStream,
    reader: crate::session_host::FrameReader,
    pub role: CollabRole,
    /// Latched on EOF or a hard error: the relay hung up. Nothing clears
    /// it — the owner of the channel drops it and reconnects. Without the
    /// latch a dead relay read exactly like an idle one, and a guest kept
    /// typing into a buffer whose ops reached nobody, with saves still
    /// gated, so the work existed only in RAM.
    dead: bool,
}

impl CollabChannel {
    /// The socket and role the launch tail exported, if this croft was
    /// started as a collab participant. Separate from [`from_env`] so the
    /// app can keep retrying the connect while the relay comes up.
    ///
    /// [`from_env`]: Self::from_env
    pub fn env_config() -> Option<(std::path::PathBuf, CollabRole)> {
        // Hermetic under test: croft exports these vars into its child
        // shells, so a `cargo test` launched from a croft session handed
        // every test-built App a live Owner seat — skipping the single-host
        // lock gate and failing the pair/collab tests that exercise it
        // (#55). Same treatment as the theme registry's config read. Tests
        // that want a collab config inject it directly.
        if crate::in_test_harness() {
            return None;
        }
        Self::env_config_from(
            std::env::var_os("CROFT_COLLAB_SOCKET"),
            std::env::var("CROFT_COLLAB_ROLE").ok(),
        )
    }

    /// The pure half of [`env_config`]: parse the launch-tail exports.
    /// Separate so the parsing contract stays testable without touching the
    /// process environment (in-process `set_var` races sibling test
    /// threads).
    ///
    /// [`env_config`]: Self::env_config
    fn env_config_from(
        socket: Option<std::ffi::OsString>,
        role: Option<String>,
    ) -> Option<(std::path::PathBuf, CollabRole)> {
        let socket = std::path::PathBuf::from(socket?);
        let role = match role?.as_str() {
            "owner" => CollabRole::Owner,
            "guest" => CollabRole::Guest,
            _ => return None,
        };
        Some((socket, role))
    }

    pub fn connect(socket: &std::path::Path, role: CollabRole) -> Option<Self> {
        let stream = std::os::unix::net::UnixStream::connect(socket).ok()?;
        // Non-blocking so the app's per-tick drain never stalls the render
        // loop, same as InnerChannel.
        stream.set_nonblocking(true).ok()?;
        Some(Self {
            stream,
            reader: crate::session_host::FrameReader::new(),
            role,
            dead: false,
        })
    }

    /// True once the relay hung up (EOF or a failed write): the channel is
    /// unusable and its owner should drop it and reconnect.
    pub fn is_dead(&self) -> bool {
        self.dead
    }

    /// Broadcast one message to the other participants. Returns false when
    /// the relay is gone (which also latches [`Self::is_dead`], so the
    /// session surfaces the loss even though callers fire-and-forget).
    pub fn send(&mut self, msg: &CollabMsg) -> bool {
        let sent = crate::session_host::write_frame_blocking(&mut self.stream, &msg.encode());
        if !sent {
            self.dead = true;
        }
        sent
    }

    /// Drain every message waiting on the channel, in arrival order.
    /// Non-blocking; malformed frames are skipped (a newer peer may speak a
    /// larger CollabMsg — ignoring what this side cannot parse beats dying).
    pub fn drain(&mut self) -> Vec<CollabMsg> {
        let mut msgs = Vec::new();
        let mut buf = [0u8; 16384];
        loop {
            match self.stream.read(&mut buf) {
                // EOF and hard errors are the relay hanging up — distinct
                // from WouldBlock (idle), which they used to be lumped with.
                Ok(0) => {
                    self.dead = true;
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    self.dead = true;
                    break;
                }
                Ok(n) => {
                    for frame in self.reader.push(&buf[..n]) {
                        if let crate::session_host::Frame::Bytes(payload) = frame
                            && let Ok(msg) = serde_json::from_slice::<CollabMsg>(&payload)
                        {
                            msgs.push(msg);
                        }
                    }
                }
            }
        }
        msgs
    }
}

/// Rewrite `key` when it equals `from` or lives under directory `from/` (#1382).
/// Returns `None` when `key` is unaffected (e.g., sibling `dir2/a.txt` when
/// moving `dir` -> `pkg`).
pub fn rekey_path(key: &str, from: &str, to: &str) -> Option<String> {
    if key == from {
        Some(to.to_string())
    } else {
        key.strip_prefix(from)
            .and_then(|rest| rest.strip_prefix('/'))
            .map(|rest| format!("{to}/{rest}"))
    }
}

/// Whether `file` is a valid, non-traversing workspace-relative collab key.
fn is_plain_collab_key(file: &str) -> bool {
    !file.is_empty()
        && std::path::Path::new(file)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Resolve a wire-supplied file key against the workspace root. Keys arrive
/// from peers (snapshot requests, ops, carets) and the MCP collab agent
/// forwards caller input verbatim, so containment is enforced here, not by
/// the sender: every component must be a plain name — a traversing or
/// absolute key must never let a guest read or edit outside the workspace.
pub fn contained_path(root: &std::path::Path, file: &str) -> Option<std::path::PathBuf> {
    let rel = std::path::Path::new(file);
    let plain = !file.is_empty()
        && rel
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    if !plain {
        return None;
    }
    let joined = root.join(rel);
    // Plain components are not enough: a normal-looking key can name a
    // symlink inside the workspace whose target lies outside it, and the
    // later open follows the link. Resolve the deepest existing ancestor
    // (the file itself may not exist) and require it to stay under the
    // resolved root; a link resolving inside the workspace remains fine.
    let canon_root = root.canonicalize().ok()?;
    let mut probe = joined.as_path();
    loop {
        match probe.canonicalize() {
            Ok(real) => return real.starts_with(&canon_root).then_some(joined),
            // Nothing exists at this depth yet; check the parent instead.
            // The walk ends at `root` itself, which trivially resolves.
            Err(_) => probe = probe.parent()?,
        }
    }
}

/// The owner's fixed site id; joiners are allocated ids from 2 up.
const OWNER_SITE: u64 = 1;

/// How long a guest waits for the owner's snapshot before giving up. A
/// workspace with no live owner (nobody answers bootstrap) degrades to
/// plain local editing instead of staying read-only forever.
const BOOTSTRAP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// How long the first unanswered SnapshotRequest waits before a re-send.
/// The relay has no replay: a request broadcast before the owner's
/// connection is registered is otherwise lost forever. Every further
/// unanswered resend doubles the wait, capped at [`SNAPSHOT_RESEND_CAP`]:
/// a guest cannot tell a lost request from a large reply still arriving,
/// and a fixed cadence made the owner re-serialize and blocking-write the
/// whole document every 500ms while a slow snapshot was already in flight.
const SNAPSHOT_RESEND: std::time::Duration = std::time::Duration::from_millis(500);

/// Ceiling on the resend backoff. Unbounded doubling scheduled the third
/// resend past [`BOOTSTRAP_TIMEOUT`] (0.5s, 1.5s, then 3.5s), so an owner
/// whose relay connection registered in the back half of the bootstrap
/// window was never re-asked and the guest silently degraded the file to
/// local-only. Capped at 1s the schedule is 0.5s, 1.5s, 2.5s: the same
/// late-owner coverage the pre-backoff fixed cadence had, at half the
/// duplicate-snapshot spam.
const SNAPSHOT_RESEND_CAP: std::time::Duration = std::time::Duration::from_secs(1);

/// How often the owner announces it is still there ([`CollabMsg::OwnerHere`]).
const OWNER_HEARTBEAT: std::time::Duration = std::time::Duration::from_secs(1);

/// How long a guest goes without the owner's heartbeat before treating the
/// owner as gone (a crash; a clean quit says [`CollabMsg::OwnerLeft`]).
/// Generous, so an owner busy for a few seconds isn't taken for gone.
const OWNER_GONE_AFTER: std::time::Duration = std::time::Duration::from_secs(15);

/// Per-file replication state on one participant.
enum DocState {
    /// Guest waiting for the owner's [`CollabMsg::SnapshotReply`]. Ops for
    /// the file arriving meanwhile are buffered and replayed after the
    /// snapshot lands (duplicates with ops already folded into the snapshot
    /// integrate as no-ops).
    Bootstrapping {
        nonce: u64,
        deadline: std::time::Instant,
        /// When to re-send the request if no reply has landed yet.
        resend_at: std::time::Instant,
        /// The wait after the next resend fires (doubles each time, capped:
        /// see [`SNAPSHOT_RESEND`] and [`SNAPSHOT_RESEND_CAP`]).
        resend_every: std::time::Duration,
        buffered: Vec<Envelope>,
        /// The newest `DocMeta` update that arrived while bootstrapping
        /// (#1098), weighed against the `SnapshotReply`'s own stamp.
        buffered_final_newline: Option<(bool, MetaStamp, u64)>,
    },
    // Boxed: CollabDoc is an order of magnitude larger than the bootstrap
    // variant, and per-file states live in a map for the session's life.
    Live(Box<CollabDoc>),
    /// The bootstrap gave up (nobody answered, or the snapshot was
    /// corrupt): the file is edited locally, by this guest alone. A latch,
    /// not an absence — forgetting the file instead made the app tick
    /// re-request it and re-arm the 3s input gate forever.
    LocalOnly,
}

/// What [`CollabSession::poll`] resolved this tick, for the app to apply to
/// its buffers. Everything is data: the session never touches an editor.
#[derive(Debug)]
pub enum CollabEvent {
    /// Remote edits resolved against the local replica; replay the spans
    /// sequentially onto the open buffer for `file`. `site` is the author's
    /// site id in that file, so the app can group one author's edits into a
    /// single undo step (#1207).
    RemoteEdit {
        file: String,
        site: u64,
        spans: Vec<ResolvedSpan>,
    },
    /// Bootstrap finished: swap the open buffer for `file` to `text` (the
    /// owner's canonical text with any buffered ops already folded in) and
    /// lift the input gate.
    Bootstrapped { file: String, text: String },
    /// No owner answered within the deadline: lift the input gate and treat
    /// the file as local-only.
    BootstrapTimedOut { file: String },
    /// A peer's `final_newline` metadata for `file` changed (#1098).
    DocMeta { file: String, final_newline: bool },
    /// A peer's caret moved in `file`.
    Caret {
        file: String,
        site: u64,
        row: usize,
        col: usize,
        name: String,
    },
    /// An AI pilot's stream into `file` started or ended.
    StreamState {
        file: String,
        site: u64,
        name: String,
        active: bool,
    },
    /// A participant asked the streaming pilot to stop and revert.
    StreamCancel,
    /// A peer's copy of a sticky note (#367).
    Note(crate::sticky_notes::Note),
    /// A joiner wants every note; the owner answers with [`Self::Note`]s.
    NotesRequested,
    /// Guest: the owner quit or went silent (#1147). Every file that was
    /// live is local-only now, so this guest saves it itself.
    OwnerLeft,
    /// Guest: an owner is back after [`Self::OwnerLeft`]. `files`, the ones
    /// that went local-only then, are forgotten, so the app re-requests them
    /// and they bootstrap from the new owner, merging the work done
    /// meanwhile.
    OwnerReturned { files: Vec<String> },
    /// The owner renamed or moved a path (`from` -> `to`) (#1382): guests
    /// retarget open tabs, carets, review boxes, and LSP state.
    Renamed { from: String, to: String },
}

impl CollabEvent {
    /// Move this event's file keys at or under `from` to `to` (#1382).
    fn rekey(&mut self, from: &str, to: &str) {
        let files: Vec<&mut String> = match self {
            Self::RemoteEdit { file, .. }
            | Self::DocMeta { file, .. }
            | Self::Bootstrapped { file, .. }
            | Self::BootstrapTimedOut { file }
            | Self::Caret { file, .. }
            | Self::StreamState { file, .. } => vec![file],
            Self::OwnerReturned { files } => files.iter_mut().collect(),
            Self::StreamCancel
            | Self::Note(_)
            | Self::NotesRequested
            | Self::OwnerLeft
            | Self::Renamed { .. } => Vec::new(),
        };
        for file in files {
            if let Some(next) = rekey_path(file, from, to) {
                *file = next;
            }
        }
    }
}

/// One participant's collab state machine: per-file replicated documents
/// over a [`CollabChannel`], with the bootstrap handshake and site-id
/// allocation (docs/MULTIPLAYER.md, Phase D). Editor-agnostic — the app
/// feeds it buffer text and applies the events it returns — so the whole
/// engine is testable headlessly through a relay socket pair.
pub struct CollabSession {
    pub role: CollabRole,
    channel: CollabChannel,
    docs: std::collections::HashMap<String, DocState>,
    /// Whether the owner's buffer for each shared file tracks an implicit
    /// trailing newline outside its line-joined CRDT text (#1098), and the
    /// stamp of the change that set it.
    doc_final_newline: std::collections::HashMap<String, (bool, MetaStamp)>,
    /// Owner: next site id to hand a joiner (the owner itself is site 1).
    /// Only the owner allocates, so ids never collide (a collision would
    /// permanently break convergence).
    next_site: u64,
    /// Guest: pairs a SnapshotReply to this session's own request. Seeded
    /// from the process id so two guests' nonces never collide (replies are
    /// broadcast, and adopting another guest's reply would clone its site).
    next_nonce: u64,
    /// This participant's display name; rides every caret broadcast so
    /// peers can tag the ghost caret (site ids are per-file and carry no
    /// identity across files).
    name: String,
    /// Owner: when the next [`CollabMsg::OwnerHere`] is due.
    heartbeat_at: std::time::Instant,
    /// Guest: when the owner's heartbeat was last heard; None until the
    /// first one (an owner too old to send them is never taken for gone).
    owner_seen: Option<std::time::Instant>,
    /// Guest: the owner left and hasn't come back.
    owner_gone: bool,
    /// Guest: files that went local-only because the owner left, rejoined
    /// when an owner comes back.
    orphaned: std::collections::HashSet<String>,
    /// Owner: the next [`CollabDoc::instance`] to mint (#1382). Seeded from
    /// the process id like `next_site`, so a restarted owner never mints an
    /// identity a message still in flight from the previous one carries.
    next_doc: u64,
}

impl CollabSession {
    pub fn read_fd(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        use std::os::fd::AsFd;
        (!self.channel.is_dead()).then(|| self.channel.stream.as_fd())
    }

    pub fn new(channel: CollabChannel, name: String) -> Self {
        Self {
            role: channel.role,
            channel,
            docs: std::collections::HashMap::new(),
            doc_final_newline: std::collections::HashMap::new(),
            // pid-seeded: a restarted owner allocating "2, 3, ..." again
            // would re-issue ids that guests surviving from the previous
            // owner already hold, permanently breaking convergence. Each
            // incarnation allocates from its own disjoint range instead.
            next_site: ((std::process::id() as u64) << 32) | (OWNER_SITE + 1),
            next_nonce: (std::process::id() as u64) << 32,
            name,
            heartbeat_at: std::time::Instant::now(),
            owner_seen: None,
            owner_gone: false,
            orphaned: std::collections::HashSet::new(),
            next_doc: ((std::process::id() as u64) << 32) | 1,
        }
    }

    /// Guest: true while the owner is gone (quit, or silent for
    /// [`OWNER_GONE_AFTER`]) and no owner has come back.
    pub fn owner_gone(&self) -> bool {
        self.owner_gone
    }

    /// Owner: tell the guests this owner is quitting, so they stop
    /// deferring saves to it (#1147). A no-op for a guest.
    pub fn leave(&mut self) {
        if self.role == CollabRole::Owner && !self.channel.is_dead() {
            self.channel.send(&CollabMsg::OwnerLeft {});
        }
    }

    /// True when `file` is replicating (bootstrap finished).
    pub fn is_live(&self, file: &str) -> bool {
        matches!(self.docs.get(file), Some(DocState::Live(_)))
    }

    /// True once the relay hung up: every later send is lost, so the app
    /// drops the session and reconnects (files re-bootstrap on request).
    pub fn disconnected(&self) -> bool {
        self.channel.is_dead()
    }

    /// True when `file` gave up bootstrapping (no owner answered): the
    /// guest edits it locally and is its only author.
    pub fn is_local_only(&self, file: &str) -> bool {
        matches!(self.docs.get(file), Some(DocState::LocalOnly))
    }

    /// Explicitly retry sharing a file that gave up bootstrapping (the
    /// collab agent's `collab_open`). The app tick never rejoins — it calls
    /// [`Self::request_file`], which respects the local-only latch, or a
    /// guest whose owner is gone would re-enter the input gate every 3s.
    pub fn rejoin_file(&mut self, file: &str) {
        if matches!(self.docs.get(file), Some(DocState::LocalOnly)) {
            self.docs.remove(file);
        }
        self.request_file(file);
    }

    /// True while `file` waits for its snapshot (the app gates edit input).
    pub fn is_bootstrapping(&self, file: &str) -> bool {
        matches!(self.docs.get(file), Some(DocState::Bootstrapping { .. }))
    }

    /// The replicated text for `file`, when live. The collab agent serves
    /// reads through this (it has no editor buffers); the app reads its own.
    pub fn doc_text(&self, file: &str) -> Option<&str> {
        match self.docs.get(file) {
            Some(DocState::Live(doc)) => Some(doc.text()),
            _ => None,
        }
    }

    /// Record whether the owner's buffer for `file` tracks an implicit final
    /// newline outside its line-joined CRDT text, broadcasting a
    /// [`CollabMsg::DocMeta`] update to live peers when the value changes
    /// (#1098). The change is stamped one version past the newest this
    /// participant has seen, so it wins over every change it saw before.
    pub fn set_doc_final_newline(&mut self, file: &str, final_newline: bool) {
        let prev = self.doc_final_newline.get(file).copied();
        if prev.is_some_and(|(value, _)| value == final_newline) {
            return;
        }
        let site = match self.docs.get(file) {
            Some(DocState::Live(doc)) => doc.site_id(),
            _ if self.role == CollabRole::Owner => OWNER_SITE,
            _ => 0,
        };
        let stamp = MetaStamp {
            version: prev.map_or(0, |(_, stamp)| stamp.version) + 1,
            site,
        };
        self.doc_final_newline
            .insert(file.to_string(), (final_newline, stamp));
        if self.is_live(file) && !self.channel.is_dead() {
            self.channel.send(&CollabMsg::DocMeta {
                file: file.to_string(),
                final_newline,
                stamp,
                doc: match self.docs.get(file) {
                    Some(DocState::Live(doc)) => doc.instance(),
                    _ => 0,
                },
            });
        }
    }

    /// Keep a peer's `final_newline` for `file` when its stamp is newer than
    /// the one held (#1098). Returns whether the flag's value changed.
    fn merge_doc_final_newline(
        &mut self,
        file: &str,
        final_newline: bool,
        stamp: MetaStamp,
    ) -> bool {
        let prev = self.doc_final_newline.get(file).copied();
        if prev.is_some_and(|(_, held)| held >= stamp) {
            return false;
        }
        self.doc_final_newline
            .insert(file.to_string(), (final_newline, stamp));
        prev.is_none_or(|(value, _)| value != final_newline)
    }

    /// Whether `file`'s owner buffer tracks an implicit final newline outside
    /// its line-joined CRDT text (#1098). Defaults to `true` when unknown.
    pub fn doc_final_newline(&self, file: &str) -> bool {
        self.known_doc_final_newline(file).unwrap_or(true)
    }

    /// Recorded implicit final-newline flag for `file`, or `None` if neither
    /// bootstrap nor `DocMeta` has established one yet (#1098).
    pub fn known_doc_final_newline(&self, file: &str) -> Option<bool> {
        self.doc_final_newline.get(file).map(|&(value, _)| value)
    }

    /// Every live file's current replicated text. Harvested as the offline
    /// merge base when the relay link is lost: it is the last text every
    /// participant agreed on, so a reconnect can replay only this side's
    /// delta instead of its whole (possibly stale) buffer.
    pub fn live_texts(&self) -> Vec<(String, String)> {
        self.docs
            .iter()
            .filter_map(|(f, d)| match d {
                DocState::Live(doc) => Some((f.clone(), doc.text().to_string())),
                _ => None,
            })
            .collect()
    }

    /// The live doc's text generation for `file` (see
    /// [`CollabDoc::text_gen`]): the editor wiring's staleness check.
    pub fn doc_gen(&self, file: &str) -> Option<u64> {
        match self.docs.get(file) {
            Some(DocState::Live(doc)) => Some(doc.text_gen()),
            _ => None,
        }
    }

    /// Every file this session tracks, with whether it is live yet (false =
    /// still bootstrapping). For status surfaces like `collab_status`.
    pub fn tracked_files(&self) -> Vec<(String, bool)> {
        self.docs
            .iter()
            .map(|(f, s)| (f.clone(), matches!(s, DocState::Live(_))))
            .collect()
    }

    /// Guest: start sharing `file` — ask the owner for its current state and
    /// buffer inbound ops until the snapshot lands. No-op if already tracked.
    pub fn request_file(&mut self, file: &str) {
        if self.role != CollabRole::Guest || self.docs.contains_key(file) {
            return;
        }
        let nonce = self.next_nonce;
        self.next_nonce += 1;
        self.channel.send(&CollabMsg::SnapshotRequest {
            file: file.to_string(),
            nonce,
        });
        let now = std::time::Instant::now();
        self.docs.insert(
            file.to_string(),
            DocState::Bootstrapping {
                nonce,
                deadline: now + BOOTSTRAP_TIMEOUT,
                resend_at: now + SNAPSHOT_RESEND,
                resend_every: SNAPSHOT_RESEND,
                buffered: Vec::new(),
                buffered_final_newline: None,
            },
        );
    }

    /// The local buffer for `file` now reads `current`: diff it against the
    /// replica (invariant 1a, extract-before-apply) and broadcast the
    /// resulting ops. Returns whether anything was sent. Quiescent when the
    /// text is unchanged — an op emitted here for a remote edit the app just
    /// applied would echo between peers forever.
    pub fn local_change(&mut self, file: &str, current: &str) -> bool {
        let Some(DocState::Live(doc)) = self.docs.get_mut(file) else {
            return false;
        };
        if doc.text() == current {
            return false;
        }
        let site = doc.site_id();
        let instance = doc.instance();
        let ops = text_delta_ops(doc, current);
        let sent = !ops.is_empty();
        for op in ops {
            self.channel.send(&CollabMsg::Op(Envelope {
                file: file.to_string(),
                site,
                op,
                doc: instance,
            }));
        }
        sent
    }

    /// This participant's site id in every live file: its wire identity.
    /// The owner is always site 1; every guest file-join is allocated a
    /// fresh id from the owner's one counter, so a guest's ids are unique
    /// across the whole relay — unlike display names, which are neither
    /// unique nor length-stable.
    pub fn my_site_ids(&self) -> Vec<u64> {
        self.docs
            .values()
            .filter_map(|d| match d {
                DocState::Live(doc) => Some(doc.site_id()),
                _ => None,
            })
            .collect()
    }

    /// Broadcast this participant's caret position in a live file.
    pub fn send_caret(&mut self, file: &str, row: usize, col: usize) {
        let Some(DocState::Live(doc)) = self.docs.get(file) else {
            return;
        };
        let site = doc.site_id();
        let instance = doc.instance();
        self.channel.send(&CollabMsg::Caret {
            file: file.to_string(),
            site,
            row,
            col,
            name: self.name.clone(),
            doc: instance,
        });
    }

    /// Broadcast that this participant's AI stream into `file` started or
    /// ended. Not doc-gated (unlike carets): the pilot announces before the
    /// file may have bootstrapped; `site` is best-effort identity, `name` is
    /// the real one.
    pub fn send_stream_state(&mut self, file: &str, active: bool) {
        let (site, doc) = match self.docs.get(file) {
            Some(DocState::Live(doc)) => (doc.site_id(), doc.instance()),
            _ => (0, 0),
        };
        self.channel.send(&CollabMsg::StreamState {
            site,
            name: self.name.clone(),
            file: file.to_string(),
            active,
            doc,
        });
    }

    /// Broadcast a sticky note's current copy (#367).
    pub fn send_note(&mut self, note: &crate::sticky_notes::Note) {
        self.channel.send(&CollabMsg::Note { note: note.clone() });
    }

    /// Ask the owner for every sticky note (a guest, on joining).
    pub fn send_notes_request(&mut self) {
        self.channel.send(&CollabMsg::NotesRequest {});
    }

    /// Owner: re-key any shared documents at or under `from` to `to` and
    /// broadcast [`CollabMsg::Renamed`] to guests (#1382). Keeps alias mappings
    /// so in-flight guest ops keyed by `from` still apply to the renamed doc.
    pub fn rename_path(&mut self, from: &str, to: &str) {
        if self.role != CollabRole::Owner
            || from == to
            || !is_plain_collab_key(from)
            || !is_plain_collab_key(to)
        {
            return;
        }
        self.apply_rename(from, to);
        self.channel.send(&CollabMsg::Renamed {
            from: from.to_string(),
            to: to.to_string(),
        });
    }

    /// Where a message about document `doc`, sent keyed `file`, belongs on
    /// this peer (#1382), or `None` to drop it. A known document is found by
    /// its identity, so a message sent before its sender heard of a rename
    /// lands under the new path. One whose document is not here is kept
    /// keyed as sent unless another document now holds that path: then it
    /// was for a file that moved away or was replaced, and applying it there
    /// would splice one document's edits into another. `doc == 0` (a peer
    /// that predates identities) routes by `file` alone.
    fn route(&self, file: &str, doc: u64) -> Option<String> {
        if doc == 0 {
            return Some(file.to_string());
        }
        let held = self.docs.iter().find_map(|(key, state)| match state {
            DocState::Live(live) if live.instance() == doc => Some(key.clone()),
            _ => None,
        });
        if held.is_some() {
            return held;
        }
        match self.docs.get(file) {
            Some(DocState::Live(other)) if other.instance() != 0 => None,
            _ => Some(file.to_string()),
        }
    }

    /// Re-key tracked docs and orphan entries for `from -> to` (#1382). Each
    /// document keeps its identity, which is how a message still keyed by the
    /// old path finds it ([`Self::route`]). For any guest doc still
    /// bootstrapping under `from`, immediately sends a fresh
    /// `SnapshotRequest` for the new key.
    fn apply_rename(&mut self, from: &str, to: &str) {
        let moved_keys: Vec<(String, String)> = self
            .docs
            .keys()
            .filter_map(|k| rekey_path(k, from, to).map(|next| (k.clone(), next)))
            .collect();
        let mut re_request: Vec<(String, u64)> = Vec::new();
        for (old_k, new_k) in moved_keys {
            if let Some(mut state) = self.docs.remove(&old_k) {
                if let DocState::Bootstrapping {
                    nonce, resend_at, ..
                } = &mut state
                {
                    *resend_at = std::time::Instant::now() + SNAPSHOT_RESEND;
                    re_request.push((new_k.clone(), *nonce));
                }
                self.docs.insert(new_k, state);
            }
        }
        for (file, nonce) in re_request {
            self.channel
                .send(&CollabMsg::SnapshotRequest { file, nonce });
        }

        let moved_flags: Vec<_> = self
            .doc_final_newline
            .keys()
            .filter_map(|key| rekey_path(key, from, to).map(|new| (key.clone(), new)))
            .collect();
        for (old, new) in moved_flags {
            if let Some(flag) = self.doc_final_newline.remove(&old) {
                self.doc_final_newline.insert(new, flag);
            }
        }
        let moved_orphans: Vec<(String, String)> = self
            .orphaned
            .iter()
            .filter_map(|k| rekey_path(k, from, to).map(|next| (k.clone(), next)))
            .collect();
        for (old_k, new_k) in moved_orphans {
            self.orphaned.remove(&old_k);
            self.orphaned.insert(new_k);
        }
    }

    /// Ask whoever is streaming on this relay to stop and revert.
    pub fn send_stream_cancel(&mut self) {
        self.channel.send(&CollabMsg::StreamCancel {});
    }

    /// Drain the channel and resolve everything into [`CollabEvent`]s
    /// (invariant 1b: the app extracts local edits before calling this).
    /// `owner_text` is the owner's buffer lookup for a file a guest wants
    /// bootstrapped: return its current text (opening it if needed) or None
    /// to decline (unreadable, binary). Guests ignore the callback.
    pub fn poll(&mut self, mut owner_text: impl FnMut(&str) -> Option<String>) -> Vec<CollabEvent> {
        self.poll_with_meta(|file| owner_text(file).map(|text| (text, true)))
    }

    /// Like [`Self::poll`], but `owner_doc` also supplies the owner buffer's
    /// `final_newline` flag so guests (such as `collab-agent`, #1098) know
    /// whether the owner tracks an implicit trailing newline outside `text`.
    pub fn poll_with_meta(
        &mut self,
        mut owner_doc: impl FnMut(&str) -> Option<(String, bool)>,
    ) -> Vec<CollabEvent> {
        let mut events = Vec::new();
        // The renames this poll heard, which lead `events` (#1382).
        let mut renames = 0;
        for msg in self.channel.drain() {
            match msg {
                CollabMsg::Op(mut env) => {
                    let Some(file) = self.route(&env.file, env.doc) else {
                        continue;
                    };
                    env.file = file;
                    match self.docs.get_mut(&env.file) {
                        Some(DocState::Live(doc)) => {
                            let spans = doc.apply_remote(&env.op);
                            if !spans.is_empty() {
                                events.push(CollabEvent::RemoteEdit {
                                    file: env.file,
                                    site: env.site,
                                    spans,
                                });
                            }
                        }
                        Some(DocState::Bootstrapping { buffered, .. }) => buffered.push(env),
                        // Not open on this peer (or degraded to local-only):
                        // ignored until opened or rejoined, then the bootstrap
                        // snapshot carries this edit anyway.
                        None | Some(DocState::LocalOnly) => {}
                    }
                }
                CollabMsg::SnapshotRequest { file, nonce } => {
                    // Only the owner answers, so a request never draws
                    // competing replies (and site allocation stays single-
                    // writer).
                    if self.role != CollabRole::Owner {
                        continue;
                    }
                    if !self.docs.contains_key(&file) {
                        let Some((text, final_newline)) = owner_doc(&file) else {
                            continue;
                        };
                        let instance = self.next_doc;
                        self.next_doc += 1;
                        self.set_doc_final_newline(&file, final_newline);
                        self.docs.insert(
                            file.clone(),
                            DocState::Live(Box::new(
                                CollabDoc::new(OWNER_SITE, &text).with_instance(instance),
                            )),
                        );
                    }
                    let Some(DocState::Live(doc)) = self.docs.get(&file) else {
                        continue;
                    };
                    let assigned_site = self.next_site;
                    self.next_site += 1;
                    let (final_newline, final_newline_stamp) = self
                        .doc_final_newline
                        .get(&file)
                        .copied()
                        .unwrap_or((true, MetaStamp::default()));
                    self.channel.send(&CollabMsg::SnapshotReply {
                        file,
                        nonce,
                        assigned_site,
                        text: doc.text().to_string(),
                        replica: doc.encode(),
                        doc: doc.instance(),
                        final_newline,
                        final_newline_stamp,
                    });
                }
                CollabMsg::SnapshotReply {
                    file,
                    nonce,
                    assigned_site,
                    text,
                    replica,
                    doc: instance,
                    final_newline,
                    final_newline_stamp,
                } => {
                    let Some(DocState::Bootstrapping {
                        nonce: want,
                        buffered,
                        buffered_final_newline,
                        ..
                    }) = self.docs.get_mut(&file)
                    else {
                        continue;
                    };
                    // Replies are broadcast; adopt only the answer to this
                    // session's own request (another guest's reply carries
                    // another guest's site id).
                    if *want != nonce {
                        continue;
                    }
                    let buffered = std::mem::take(buffered);
                    let buffered_fnl = buffered_final_newline.take();
                    let Ok(doc) = CollabDoc::from_snapshot(assigned_site, &text, &replica) else {
                        // Corrupt snapshot: give up as if nobody answered.
                        self.docs.insert(file.clone(), DocState::LocalOnly);
                        events.push(CollabEvent::BootstrapTimedOut { file });
                        continue;
                    };
                    let mut doc = doc.with_instance(instance);
                    // Ops that raced the reply fold into the bootstrap text;
                    // ones the snapshot already contained integrate as
                    // duplicates (no-ops). One for another document that held
                    // this path (#1382) is not this document's.
                    for env in &buffered {
                        if env.doc == 0 || instance == 0 || env.doc == instance {
                            let _ = doc.apply_remote(&env.op);
                        }
                    }
                    let final_text = doc.text().to_string();
                    // The snapshot's flag, unless a change stamped after it
                    // arrived while bootstrapping.
                    let resolved = buffered_fnl
                        .filter(|&(_, stamp, doc)| {
                            stamp > final_newline_stamp
                                && (doc == 0 || instance == 0 || doc == instance)
                        })
                        .map(|(flag, stamp, _)| (flag, stamp))
                        .unwrap_or((final_newline, final_newline_stamp));
                    self.doc_final_newline.insert(file.clone(), resolved);
                    self.docs
                        .insert(file.clone(), DocState::Live(Box::new(doc)));
                    events.push(CollabEvent::Bootstrapped {
                        file,
                        text: final_text,
                    });
                }
                CollabMsg::DocMeta {
                    file,
                    final_newline,
                    stamp,
                    doc,
                } => {
                    let Some(file) = self.route(&file, doc) else {
                        continue;
                    };
                    if let Some(DocState::Bootstrapping {
                        buffered_final_newline,
                        ..
                    }) = self.docs.get_mut(&file)
                    {
                        if buffered_final_newline.is_none_or(|(_, held, _)| held < stamp) {
                            *buffered_final_newline = Some((final_newline, stamp, doc));
                        }
                        continue;
                    }
                    if self.merge_doc_final_newline(&file, final_newline, stamp) {
                        events.push(CollabEvent::DocMeta {
                            file,
                            final_newline,
                        });
                    }
                }
                CollabMsg::Caret {
                    file,
                    site,
                    row,
                    col,
                    name,
                    doc,
                } => {
                    let Some(file) = self.route(&file, doc) else {
                        continue;
                    };
                    events.push(CollabEvent::Caret {
                        file,
                        site,
                        row,
                        col,
                        name,
                    });
                }
                CollabMsg::StreamState {
                    site,
                    name,
                    file,
                    active,
                    doc,
                } => {
                    let Some(file) = self.route(&file, doc) else {
                        continue;
                    };
                    events.push(CollabEvent::StreamState {
                        file,
                        site,
                        name,
                        active,
                    });
                }
                CollabMsg::StreamCancel {} => events.push(CollabEvent::StreamCancel),
                CollabMsg::Note { note } => events.push(CollabEvent::Note(note)),
                CollabMsg::NotesRequest {} => {
                    if self.role == CollabRole::Owner {
                        events.push(CollabEvent::NotesRequested);
                    }
                }
                CollabMsg::OwnerHere {} if self.role == CollabRole::Guest => {
                    self.owner_seen = Some(std::time::Instant::now());
                    if std::mem::take(&mut self.owner_gone) {
                        let files: Vec<String> = self
                            .orphaned
                            .drain()
                            .filter(|f| matches!(self.docs.get(f), Some(DocState::LocalOnly)))
                            .collect();
                        for file in &files {
                            self.docs.remove(file);
                        }
                        events.push(CollabEvent::OwnerReturned { files });
                    }
                }
                CollabMsg::OwnerLeft {} if self.role == CollabRole::Guest => {
                    self.orphan_live_files(&mut events);
                }
                CollabMsg::OwnerHere {} | CollabMsg::OwnerLeft {} => {}
                CollabMsg::Renamed { from, to }
                    if self.role == CollabRole::Guest
                        && from != to
                        && is_plain_collab_key(&from)
                        && is_plain_collab_key(&to) =>
                {
                    self.apply_rename(&from, &to);
                    // This poll's earlier events were resolved against the
                    // old paths, but the docs have moved already: the app
                    // must move its tabs first, then apply them under the new
                    // paths. A bootstrap handled the other way round replayed
                    // a reconnecting guest's offline edits against the old
                    // path, which no longer had a doc, and lost them.
                    for event in &mut events[renames..] {
                        event.rekey(&from, &to);
                    }
                    events.insert(renames, CollabEvent::Renamed { from, to });
                    renames += 1;
                }
                CollabMsg::Renamed { .. } => {}
            }
        }
        let now = std::time::Instant::now();
        if self.role == CollabRole::Owner && now >= self.heartbeat_at {
            self.heartbeat_at = now + OWNER_HEARTBEAT;
            self.channel.send(&CollabMsg::OwnerHere {});
        }
        if self
            .owner_seen
            .is_some_and(|seen| now.duration_since(seen) > OWNER_GONE_AFTER)
        {
            self.orphan_live_files(&mut events);
        }
        // Give up on bootstraps nobody answered (no owner running).
        let timed_out: Vec<String> = self
            .docs
            .iter()
            .filter_map(|(file, state)| match state {
                DocState::Bootstrapping { deadline, .. } if now > *deadline => Some(file.clone()),
                _ => None,
            })
            .collect();
        for file in timed_out {
            // A latch, not a removal: the app tick re-requests any open file
            // that is neither live nor bootstrapping, so a forgotten file
            // re-entered the input gate 16ms after every give-up.
            self.docs.insert(file.clone(), DocState::LocalOnly);
            events.push(CollabEvent::BootstrapTimedOut { file });
        }
        // Re-send unanswered requests: the relay has no replay, so the
        // original broadcast may have missed an owner whose connection was
        // not yet registered (or who connected moments later).
        let mut resend = Vec::new();
        for (file, state) in self.docs.iter_mut() {
            if let DocState::Bootstrapping {
                nonce,
                resend_at,
                resend_every,
                ..
            } = state
                && now >= *resend_at
            {
                *resend_every = (*resend_every * 2).min(SNAPSHOT_RESEND_CAP);
                *resend_at = now + *resend_every;
                resend.push((file.clone(), *nonce));
            }
        }
        for (file, nonce) in resend {
            self.channel
                .send(&CollabMsg::SnapshotRequest { file, nonce });
        }
        events
    }

    /// Guest: the owner is gone (#1147). Every live file goes local-only,
    /// so the app's save gate stands down and this guest writes it.
    fn orphan_live_files(&mut self, events: &mut Vec<CollabEvent>) {
        self.owner_seen = None;
        if self.owner_gone {
            return;
        }
        self.owner_gone = true;
        for (file, _) in self.live_texts() {
            self.docs.insert(file.clone(), DocState::LocalOnly);
            self.orphaned.insert(file);
        }
        events.push(CollabEvent::OwnerLeft);
    }
}

impl Drop for CollabSession {
    /// An owner says goodbye however it goes away (#1147), so its guests
    /// stop deferring saves to it at once.
    fn drop(&mut self) {
        self.leave();
    }
}

/// How long the relay lets one forwarding write block before treating the
/// peer as wedged and dropping it. Shorter than the clients' own
/// frame-write deadline, so the relay recovers (and traffic resumes for
/// healthy peers) before any client gives its connection up for dead.
const RELAY_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

// The ordering above is a recovery guarantee, not a coincidence: hold it
// against future edits to either constant.
const _: () = assert!(
    RELAY_WRITE_TIMEOUT.as_millis() < crate::session_host::WRITE_FRAME_DEADLINE.as_millis()
);

type Peer = std::sync::Arc<std::sync::Mutex<std::os::unix::net::UnixStream>>;

/// One connection: reassemble whole frames from this peer and forward each,
/// atomically, to every other peer. Reframing (not raw byte forwarding) is
/// what keeps two senders' frames from interleaving mid-message at a receiver.
fn relay_client(
    mut rx: std::os::unix::net::UnixStream,
    me: &Peer,
    state: &std::sync::Arc<std::sync::Mutex<RelayState>>,
    wake_tx: &std::sync::Arc<std::os::unix::net::UnixStream>,
    stale_probe_grace: std::time::Duration,
) {
    use crate::session_host::{Frame, FrameReader, encode_bytes_frame};
    let connected_at = std::time::Instant::now();
    let mut received_any = false;
    let mut reader = FrameReader::new();
    let mut buf = [0u8; 16384];
    loop {
        let n = match rx.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        received_any = true;
        for frame in reader.push(&buf[..n]) {
            let Frame::Bytes(payload) = frame else {
                continue;
            };
            let out = encode_bytes_frame(&payload);
            let mut st = state.lock().unwrap();
            st.clients.retain(|c| {
                if std::sync::Arc::ptr_eq(c, me) {
                    return true;
                }
                let mut s = c.lock().unwrap();
                if s.write_all(&out).is_ok() {
                    return true;
                }
                // Timed out (wedged peer) or gone: shut the socket down so
                // the peer's reader thread sees EOF and cleans up — merely
                // forgetting the write clone left the connection half-alive.
                let _ = s.shutdown(std::net::Shutdown::Both);
                false
            });
        }
    }
    let became_empty = {
        let mut st = state.lock().unwrap();
        st.clients.retain(|c| !std::sync::Arc::ptr_eq(c, me));
        let now = std::time::Instant::now();
        if !received_any && connected_at.elapsed() < RELAY_PROBE_MAX_LIFE {
            st.probe_until = Some(now + stale_probe_grace);
        }
        if st.clients.is_empty() {
            st.empty_since = Some(now);
            true
        } else {
            false
        }
    };
    if became_empty {
        let _ = (&**wake_tx).write(&[1]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Under `cfg(test)`, `env_config` is hermetic (#55, #37), while the pure
    /// `env_config_from` parser enforces the launch-tail role contract and
    /// `detached_relay_argv` formats the relay CLI invocation.
    #[test]
    fn env_config_and_relay_argv_launch_contract() {
        assert_eq!(
            CollabChannel::env_config(),
            None,
            "a test-built App must not inherit the launching shell's collab seat"
        );

        let sock = std::ffi::OsString::from("/tmp/collab.sock");
        for (label, s, role, expected) in [
            (
                "owner",
                Some(sock.clone()),
                Some("owner"),
                Some((
                    std::path::PathBuf::from("/tmp/collab.sock"),
                    CollabRole::Owner,
                )),
            ),
            (
                "guest",
                Some(sock.clone()),
                Some("guest"),
                Some((
                    std::path::PathBuf::from("/tmp/collab.sock"),
                    CollabRole::Guest,
                )),
            ),
            ("unknown role", Some(sock.clone()), Some("navigator"), None),
            ("missing role", Some(sock), None, None),
            ("missing socket", None, Some("owner"), None),
        ] {
            assert_eq!(
                CollabChannel::env_config_from(s, role.map(str::to_string)),
                expected,
                "{label}"
            );
        }

        assert_eq!(
            detached_relay_argv(std::path::Path::new("/x/abc.collab.sock")),
            vec!["collab-relay", "--socket", "/x/abc.collab.sock"]
        );
    }

    /// Concurrent inserts, overlapping insert+delete, and snapshot-bootstrapped
    /// replicas all converge, while corrupt snapshot bytes fail loudly.
    #[test]
    fn collab_doc_concurrent_edits_and_snapshots_converge() {
        // Concurrent inserts at opposite ends.
        let mut a = CollabDoc::new(1, "abc");
        let mut b = a.fork(2);
        let op_a = a.local_insert(0, "X");
        let op_b = b.local_insert(3, "Y");
        a.apply_remote(&op_b);
        b.apply_remote(&op_a);
        assert_eq!(a.text(), b.text(), "concurrent inserts must converge");
        assert_eq!(a.text(), "XabcY");

        // Concurrent insert and delete over overlapping regions.
        let mut a = CollabDoc::new(1, "hello world");
        let mut b = a.fork(2);
        let op_a = a.local_insert(5, " dear");
        let op_b = b.local_delete(6, 5);
        a.apply_remote(&op_b);
        b.apply_remote(&op_a);
        assert_eq!(a.text(), b.text(), "insert+delete must converge");

        // Snapshot bootstrap round-trip and post-join concurrent convergence.
        let mut a = CollabDoc::new(1, "fn main() {}\n");
        let _ = a.local_insert(0, "// header\n");
        let mut b = CollabDoc::from_snapshot(2, a.text(), &a.encode()).expect("decode snapshot");
        assert_eq!(b.text(), a.text());
        let op_a = a.local_insert(0, "A");
        let at = b.text().len();
        let op_b = b.local_insert(at, "B");
        a.apply_remote(&op_b);
        b.apply_remote(&op_a);
        assert_eq!(a.text(), b.text(), "post-snapshot edits must converge");

        // Corrupt snapshot bytes are rejected.
        let c = CollabDoc::new(1, "abc");
        let mut bytes = c.encode();
        if let Some(last) = bytes.last_mut() {
            *last ^= 0xff;
        }
        assert!(CollabDoc::from_snapshot(2, c.text(), &bytes).is_err());
    }

    /// Replay every span a batch returns onto a shadow string, in order.
    /// Keeping the shadow equal to the doc pins the sequential replay
    /// contract the editor wiring depends on.
    fn replay(shadow: &mut String, spans: &[ResolvedSpan]) {
        for s in spans {
            shadow.replace_range(s.at..s.at + s.deleted, &s.inserted);
        }
    }

    /// Out-of-order dependent insertions and deletions arriving before their
    /// prerequisite insertions drain cleanly via the backlog and emit
    /// sequentially replayable `ResolvedSpan`s.
    #[test]
    fn collab_doc_out_of_order_backlog_drains_and_emits_replayable_spans() {
        // Out-of-order dependent inserts: e and d arrive before c.
        let mut a = CollabDoc::new(1, "ab");
        let mut b = a.fork(2);
        let op_c = a.local_insert(2, "c");
        let op_d = a.local_insert(3, "d");
        let op_e = a.local_insert(4, "e");
        assert_eq!(a.text(), "abcde");
        b.apply_remote(&op_e);
        b.apply_remote(&op_d);
        b.apply_remote(&op_c);
        assert_eq!(b.text(), a.text(), "backlogged inserts must drain");

        // Deletion arriving before its insertion.
        let mut a = CollabDoc::new(1, "Hello");
        let mut b = a.fork(2);
        let mut c = a.fork(3);
        let ins = a.local_insert(5, " world!");
        b.apply_remote(&ins);
        let del = b.local_delete(5, 6);
        c.apply_remote(&del);
        c.apply_remote(&ins);
        assert_eq!(c.text(), b.text(), "backlogged deletion must drain");
        assert_eq!(c.text(), "Hello!");

        // Sequential span replay matches the replica across backlogged drain + delete.
        let mut a = CollabDoc::new(1, "ab");
        let mut b = a.fork(2);
        let mut shadow = String::from("ab");
        let op_c = a.local_insert(2, "c");
        let op_d = a.local_insert(3, "d");
        let del = a.local_delete(0, 1);
        replay(&mut shadow, &b.apply_remote(&op_d));
        replay(&mut shadow, &b.apply_remote(&op_c));
        replay(&mut shadow, &b.apply_remote(&del));
        assert_eq!(b.text(), a.text());
        assert_eq!(shadow, b.text(), "spans must replay the doc's changes");
    }

    /// Wire messages (`Op`, `SnapshotRequest`, `SnapshotReply`, legacy/named
    /// `Caret`, `StreamState`, `StreamCancel`) and bare `Op`s round-trip
    /// through JSON serde and integrate cleanly.
    #[test]
    fn collab_wire_messages_and_ops_round_trip_through_serde() {
        let mut a = CollabDoc::new(1, "abc");
        let mut b = a.fork(2);
        let op = a.local_insert(1, "ZZ");
        let op_bytes = serde_json::to_vec(&op).expect("serialize op");
        let decoded_op: Op = serde_json::from_slice(&op_bytes).expect("deserialize op");
        b.apply_remote(&decoded_op);
        assert_eq!(b.text(), "aZZbc");

        for msg in [
            CollabMsg::Op(Envelope {
                file: "src/f.rs".into(),
                site: 1,
                op,
                doc: 9,
            }),
            CollabMsg::SnapshotRequest {
                file: "src/f.rs".into(),
                nonce: 7,
            },
            CollabMsg::SnapshotReply {
                file: "src/f.rs".into(),
                nonce: 7,
                assigned_site: 2,
                text: a.text().to_string(),
                replica: a.encode(),
                doc: 9,
                final_newline: true,
                final_newline_stamp: MetaStamp::default(),
            },
            CollabMsg::DocMeta {
                doc: 9,
                file: "src/f.rs".into(),
                final_newline: false,
                stamp: MetaStamp {
                    version: 3,
                    site: 2,
                },
            },
        ] {
            let bytes = serde_json::to_vec(&msg).expect("serialize");
            let decoded: CollabMsg = serde_json::from_slice(&bytes).expect("deserialize");
            assert_eq!(
                std::mem::discriminant(&decoded),
                std::mem::discriminant(&msg)
            );
        }

        // Legacy 0.1.632 Caret without `name` defaults empty; named Caret round-trips.
        let old = br#"{"Caret":{"file":"f","site":2,"row":0,"col":0}}"#;
        match serde_json::from_slice::<CollabMsg>(old).expect("old caret parses") {
            CollabMsg::Caret { name, .. } => assert_eq!(name, ""),
            other => panic!("expected caret, got {other:?}"),
        }
        let named = CollabMsg::Caret {
            file: "f".into(),
            site: 2,
            row: 1,
            col: 3,
            name: "claude".into(),
            doc: 9,
        };
        match serde_json::from_slice::<CollabMsg>(&serde_json::to_vec(&named).unwrap()).unwrap() {
            CollabMsg::Caret { name, row, col, .. } => {
                assert_eq!((name.as_str(), row, col), ("claude", 1, 3));
            }
            other => panic!("expected caret, got {other:?}"),
        }

        let state = CollabMsg::StreamState {
            site: 2,
            name: "claude".into(),
            file: "src/f.rs".into(),
            active: true,
            doc: 9,
        };
        match serde_json::from_slice::<CollabMsg>(&serde_json::to_vec(&state).unwrap()).unwrap() {
            CollabMsg::StreamState {
                site,
                name,
                file,
                active,
                ..
            } => {
                assert_eq!(
                    (site, name.as_str(), file.as_str(), active),
                    (2, "claude", "src/f.rs", true)
                );
            }
            other => panic!("expected stream state, got {other:?}"),
        }
        let cancel = CollabMsg::StreamCancel {};
        assert!(matches!(
            serde_json::from_slice::<CollabMsg>(&serde_json::to_vec(&cancel).unwrap()).unwrap(),
            CollabMsg::StreamCancel {}
        ));
    }

    /// A frame carrying a CollabMsg variant this build does not know (a newer
    /// peer on the same relay) is skipped by drain, never an error — this is
    /// the interop guarantee the new stream messages rely on against 0.1.633
    /// peers.
    #[test]
    fn drain_skips_unknown_wire_variants() {
        use std::io::Write;
        let (mut tx, rx) = std::os::unix::net::UnixStream::pair().unwrap();
        rx.set_nonblocking(true).unwrap();
        let mut channel = CollabChannel {
            stream: rx,
            reader: crate::session_host::FrameReader::new(),
            role: CollabRole::Guest,
            dead: false,
        };
        let bogus = crate::session_host::encode_bytes_frame(br#"{"FutureVariant":{"whatever":1}}"#);
        tx.write_all(&bogus).unwrap();
        let known = CollabMsg::StreamCancel {};
        tx.write_all(&known.encode()).unwrap();
        tx.flush().unwrap();
        // Both frames are already in the socketpair buffer; drain sees them.
        let msgs = channel.drain();
        assert_eq!(msgs.len(), 1, "bogus variant skipped, known one kept");
        assert!(matches!(msgs[0], CollabMsg::StreamCancel {}));
    }

    /// `merge_offline_texts` preserves disjoint edits, prefers ours on
    /// conflicting lines/insertions, keeps touching insertions and replacements
    /// without dropping either, and short-circuits when one side is quiet.
    #[test]
    fn merge_offline_texts_handles_disjoint_conflicting_touching_and_quiet_cases() {
        for (label, base, ours, theirs, expected) in [
            (
                "disjoint replacements",
                "alpha\nbeta\ngamma",
                "OFFLINE alpha\nbeta\ngamma",
                "alpha\nbeta\nOWNER gamma",
                "OFFLINE alpha\nbeta\nOWNER gamma",
            ),
            (
                "disjoint insertions",
                "a\nb\nc",
                "x\na\nb\nc",
                "a\nb\nc\ny",
                "x\na\nb\nc\ny",
            ),
            (
                "their deletion with our edit",
                "a\nb\nc",
                "a EDIT\nb\nc",
                "a\nc",
                "a EDIT\nc",
            ),
            (
                "conflicting line prefers ours",
                "alpha\nbeta",
                "OURS\nbeta",
                "THEIRS\nbeta",
                "OURS\nbeta",
            ),
            (
                "same-point insertions prefer ours",
                "a\nb",
                "a\nX\nb",
                "a\nY\nb",
                "a\nX\nb",
            ),
            (
                "our insertion touching their replacement",
                "a\nb",
                "X\na\nb",
                "A\nb",
                "X\nA\nb",
            ),
            (
                "our replacement touching their insertion",
                "a\nb",
                "A\nb",
                "X\na\nb",
                "A\nX\nb",
            ),
            (
                "ours quiet returns theirs",
                "base",
                "base",
                "theirs",
                "theirs",
            ),
            ("theirs quiet returns ours", "base", "ours", "base", "ours"),
        ] {
            assert_eq!(merge_offline_texts(base, ours, theirs), expected, "{label}");
        }
    }

    /// `text_delta_ops` extracts convergent ops for single edits, multiple
    /// disjoint change runs, multibyte UTF-8, wholesale reloads, and concurrent
    /// two-sided transitions, while emitting nothing when text is unchanged.
    #[test]
    fn text_delta_ops_extract_and_converge_across_edits_multibyte_noop_and_concurrency() {
        for (label, old, new, expect_ops) in [
            ("basic insert", "hello world", "hello brave new world", true),
            (
                "multiple change runs",
                "aaa bbb ccc ddd",
                "bbb XYZ ddd eee",
                true,
            ),
            (
                "multibyte UTF-8",
                "héllo wörld",
                "héllo, schöne Wörld",
                true,
            ),
            ("unchanged emits nothing", "same text", "same text", false),
            (
                "wholesale replacement",
                "the quick brown fox\njumps over\n",
                "an entirely different\nbuffer\nnow\n",
                true,
            ),
        ] {
            let mut a = CollabDoc::new(1, old);
            let mut b = a.fork(2);
            let ops = text_delta_ops(&mut a, new);
            assert_eq!(!ops.is_empty(), expect_ops, "{label}");
            assert_eq!(a.text(), new, "{label}");
            for op in &ops {
                b.apply_remote(op);
            }
            assert_eq!(b.text(), a.text(), "{label}");
        }

        // Concurrent diff extraction on two forks converges.
        let mut a = CollabDoc::new(1, "shared base line");
        let mut b = a.fork(2);
        let ops_a = text_delta_ops(&mut a, "shared MODIFIED base line");
        let ops_b = text_delta_ops(&mut b, "shared base line plus tail");
        for op in &ops_b {
            a.apply_remote(op);
        }
        for op in &ops_a {
            b.apply_remote(op);
        }
        assert_eq!(a.text(), b.text(), "concurrent delta ops must converge");
    }

    /// `byte_offset` and `position` round-trip multibyte lines and align with
    /// `CollabDoc`'s joined text coordinates.
    #[test]
    fn byte_offset_and_position_round_trip_multibyte_and_integrate_with_doc() {
        let lines = vec![String::from("héllo"), String::from("wörld")];
        assert_eq!(byte_offset(&lines, 0, 3), 4);
        assert_eq!(byte_offset(&lines, 0, 5), 6);
        assert_eq!(byte_offset(&lines, 1, 2), 10);

        for (row, line) in lines.iter().enumerate() {
            for col in 0..=line.chars().count() {
                let off = byte_offset(&lines, row, col);
                assert_eq!(position(&lines, off), (row, col), "row {row} col {col}");
            }
        }

        let lines = vec![String::from("foo"), String::from("bar")];
        let joined = lines.join("\n");
        let mut a = CollabDoc::new(1, &joined);
        let mut b = a.fork(2);
        let op = a.local_insert(byte_offset(&lines, 1, 0), "X");
        b.apply_remote(&op);
        assert_eq!(a.text(), "foo\nXbar");
        assert_eq!(b.text(), a.text());
    }

    /// `ensure_relay` and `relay_serve` are attach-or-create: a live relay on
    /// the socket short-circuits both instead of being stolen from (a second
    /// bind would strand the first relay's clients mid-session).
    ///
    /// The invariant is asserted DIRECTLY — a fresh connect after both calls
    /// must still land on THIS listener's accept queue (#30). The old proxy
    /// assert (`!is_alive` after dropping the listener) claimed a global
    /// property instead: that no process anywhere holds a listening fd for
    /// the path. On macOS `bind` cannot set CLOEXEC atomically, so a
    /// concurrent test thread's fork/spawn can inherit the listener fd in
    /// that window and keep the socket connectable after the drop — a
    /// hygiene accident of the parallel suite, not a steal, and the flake
    /// this test was known for. Routing-through-accept is immune: an
    /// inherited duplicate shares OUR queue, while a thief that rebound the
    /// path would swallow the fresh connect and accept() would come up dry.
    #[test]
    fn a_live_relay_is_not_stolen_from() {
        use std::os::unix::net::UnixListener;
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("c.collab.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();

        ensure_relay(&socket).expect("alive socket short-circuits");
        relay_serve(&socket).expect("alive socket short-circuits");

        // Drain the probe connections the two calls queued on us, then
        // prove a fresh connect still routes here: the path was not rebound.
        while listener.accept().is_ok() {}
        let _probe = std::os::unix::net::UnixStream::connect(&socket)
            .expect("the listener still owns the path");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match listener.accept() {
                Ok(_) => break,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "the fresh connect never reached this listener: the \
                         socket path was rebound out from under it"
                    );
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(e) => panic!("accept failed: {e}"),
            }
        }
    }

    /// Start a relay on a temp socket and connect a session to it in `role`.
    fn session_pair() -> (tempfile::TempDir, CollabSession, CollabSession) {
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s.collab.sock");
        {
            let s = socket.clone();
            std::thread::spawn(move || {
                let _ = relay_serve(&s);
            });
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let owner = loop {
            if let Some(ch) = CollabChannel::connect(&socket, CollabRole::Owner) {
                break CollabSession::new(ch, "owner".into());
            }
            assert!(Instant::now() < deadline, "relay never came up");
            std::thread::sleep(Duration::from_millis(10));
        };
        let guest = CollabSession::new(
            CollabChannel::connect(&socket, CollabRole::Guest).expect("guest connects"),
            "guest".into(),
        );
        (dir, owner, guest)
    }

    /// Pump both sessions until `done` says so or the deadline passes,
    /// collecting every event per side. The owner serves one file.
    fn pump(
        owner: &mut CollabSession,
        guest: &mut CollabSession,
        owner_text: &str,
        done: impl Fn(&[CollabEvent], &[CollabEvent]) -> bool,
    ) -> (Vec<CollabEvent>, Vec<CollabEvent>) {
        use std::time::{Duration, Instant};
        let deadline = Instant::now() + Duration::from_secs(5);
        let (mut oe, mut ge) = (Vec::new(), Vec::new());
        while !done(&oe, &ge) {
            assert!(Instant::now() < deadline, "sessions never settled");
            oe.extend(owner.poll(|_| Some(owner_text.to_string())));
            ge.extend(guest.poll(|_| None));
            std::thread::sleep(Duration::from_millis(5));
        }
        (oe, ge)
    }

    /// #1147: a guest that never heard a heartbeat (legacy owner) never marks
    /// the owner gone, while once heartbeats are heard a lapse past
    /// [`OWNER_GONE_AFTER`] orphans live files to local-only and a subsequent
    /// heartbeat rejoins them via `OwnerReturned`.
    #[test]
    fn owner_heartbeat_lapse_orphans_files_while_silent_legacy_owner_stays_live() {
        let (_dir, mut owner, mut guest) = session_pair();
        guest.request_file("plan.txt");

        // Phase 1: bootstrap with owner heartbeats suppressed (legacy owner).
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !guest.is_live("plan.txt") {
            assert!(std::time::Instant::now() < deadline, "never bootstrapped");
            owner.heartbeat_at = std::time::Instant::now() + OWNER_GONE_AFTER * 4;
            owner.poll(|_| Some("Due: Friday".to_string()));
            guest.poll(|_| None);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(guest.owner_seen.is_none());
        for _ in 0..20 {
            let ev = guest.poll(|_| None);
            assert!(!ev.iter().any(|e| matches!(e, CollabEvent::OwnerLeft)));
            let ev = owner.poll(|_| None);
            assert!(!ev.iter().any(|e| matches!(e, CollabEvent::OwnerLeft)));
        }
        assert!(!guest.owner_gone() && guest.is_live("plan.txt"));

        // Phase 2: let the owner heartbeat, then simulate a lapse and return.
        owner.heartbeat_at = std::time::Instant::now();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while guest.owner_seen.is_none() {
            assert!(std::time::Instant::now() < deadline, "no heartbeat heard");
            owner.poll(|_| Some("Due: Friday".to_string()));
            guest.poll(|_| None);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        guest.owner_seen = Some(std::time::Instant::now() - OWNER_GONE_AFTER * 2);
        let events = guest.poll(|_| None);
        assert!(events.iter().any(|e| matches!(e, CollabEvent::OwnerLeft)));
        assert!(guest.owner_gone() && guest.is_local_only("plan.txt"));

        let (_, ge) = pump(&mut owner, &mut guest, "Due: Friday", |_, ge| {
            ge.iter()
                .any(|e| matches!(e, CollabEvent::OwnerReturned { .. }))
        });
        assert!(ge.iter().any(|e| matches!(
            e,
            CollabEvent::OwnerReturned { files } if files == &vec!["plan.txt".to_string()]
        )));
        assert!(!guest.owner_gone() && !guest.is_local_only("plan.txt"));
    }

    /// End-to-end session lifecycle over the relay: guest bootstrap allocates
    /// pid-seeded site ids, single-sided edits and carets propagate, concurrent
    /// edits converge on both sides, and unchanged re-extraction stays quiet
    /// without echoing remote edits.
    #[test]
    fn collab_sessions_bootstrap_pid_sites_converge_and_do_not_echo() {
        let (_dir, mut owner, mut guest) = session_pair();

        guest.request_file("src/f.rs");
        assert!(guest.is_bootstrapping("src/f.rs"));
        let (_, ge) = pump(&mut owner, &mut guest, "hello world", |_, ge| {
            ge.iter()
                .any(|e| matches!(e, CollabEvent::Bootstrapped { .. }))
        });
        let text = ge
            .iter()
            .find_map(|e| match e {
                CollabEvent::Bootstrapped { text, .. } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(text, "hello world");
        assert!(guest.is_live("src/f.rs"));
        assert!(owner.is_live("src/f.rs"), "answering seeds the owner doc");

        let expected_site = ((std::process::id() as u64) << 32) | (OWNER_SITE + 1);
        assert_eq!(
            guest.my_site_ids(),
            vec![expected_site],
            "the first allocated site id must come from the pid-seeded range"
        );

        // Single-sided edit + caret propagation.
        assert!(guest.local_change("src/f.rs", "hello brave world"));
        guest.send_caret("src/f.rs", 0, 5);
        let (oe, _) = pump(&mut owner, &mut guest, "hello world", |oe, _| {
            oe.iter()
                .any(|e| matches!(e, CollabEvent::RemoteEdit { .. }))
                && oe.iter().any(|e| matches!(e, CollabEvent::Caret { .. }))
        });
        assert_eq!(owner.doc_text("src/f.rs"), Some("hello brave world"));
        assert!(oe.iter().any(
            |e| matches!(e, CollabEvent::Caret { row: 0, col: 5, name, .. } if name == "guest")
        ));

        // Concurrent edits on both sides converge.
        assert!(owner.local_change("src/f.rs", "MODIFIED hello brave world"));
        assert!(guest.local_change("src/f.rs", "hello brave world plus tail"));
        pump(&mut owner, &mut guest, "hello world", |oe, ge| {
            oe.iter()
                .any(|e| matches!(e, CollabEvent::RemoteEdit { .. }))
                && ge
                    .iter()
                    .any(|e| matches!(e, CollabEvent::RemoteEdit { .. }))
        });
        assert_eq!(owner.doc_text("src/f.rs"), guest.doc_text("src/f.rs"));

        // Re-extracting converged buffers emits nothing and the wire stays quiet.
        let converged = owner.doc_text("src/f.rs").unwrap().to_string();
        assert!(!owner.local_change("src/f.rs", &converged));
        assert!(!guest.local_change("src/f.rs", &converged));
        for _ in 0..20 {
            assert!(owner.poll(|_| None).is_empty(), "owner must stay quiet");
            assert!(guest.poll(|_| None).is_empty(), "guest must stay quiet");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// Session-level control traffic travels without any doc being live:
    /// sticky notes (#367) travel both ways while `NotesRequest` reaches only
    /// the owner, and `StreamState`/`StreamCancel` propagate across sessions.
    #[test]
    fn collab_sessions_carry_sticky_notes_and_stream_control_messages() {
        let (_dir, mut owner, mut guest) = session_pair();
        let mut notes = crate::sticky_notes::Notes::default();
        let note = notes.add("guest", "src/f.rs", 2, "let x = 1;", "why 1?");
        guest.send_note(&note);
        guest.send_notes_request();
        let (oe, _) = pump(&mut owner, &mut guest, "unused", |oe, _| {
            oe.iter().any(|e| matches!(e, CollabEvent::Note(_)))
                && oe.iter().any(|e| matches!(e, CollabEvent::NotesRequested))
        });
        assert!(
            oe.iter()
                .any(|e| matches!(e, CollabEvent::Note(n) if n == &note))
        );

        owner.send_notes_request();
        owner.send_note(&note);
        let (_, ge) = pump(&mut owner, &mut guest, "unused", |_, ge| {
            ge.iter().any(|e| matches!(e, CollabEvent::Note(_)))
        });
        assert!(
            !ge.iter().any(|e| matches!(e, CollabEvent::NotesRequested)),
            "only the owner answers for the notes"
        );

        guest.send_stream_state("src/f.rs", true);
        let (oe, _) = pump(&mut owner, &mut guest, "unused", |oe, _| {
            oe.iter()
                .any(|e| matches!(e, CollabEvent::StreamState { .. }))
        });
        assert!(oe.iter().any(|e| matches!(
            e,
            CollabEvent::StreamState { file, name, active: true, .. }
                if file == "src/f.rs" && name == "guest"
        )));

        owner.send_stream_cancel();
        let (_, ge) = pump(&mut owner, &mut guest, "unused", |_, ge| {
            ge.iter().any(|e| matches!(e, CollabEvent::StreamCancel))
        });
        assert!(ge.iter().any(|e| matches!(e, CollabEvent::StreamCancel)));
    }

    /// One peer that stops reading (SIGSTOPped, or wedged mid-write) must
    /// not take the whole session down: the relay used to blocking-write to
    /// every peer while holding the global client list mutex, so a full
    /// send buffer wedged the forwarding thread, which starved every other
    /// peer's writes AND blocked their reader threads on the same mutex —
    /// a three-process deadlock. A bounded write drops the wedged peer and
    /// traffic keeps flowing to the rest.
    #[test]
    fn a_wedged_peer_cannot_deadlock_the_relay() {
        use std::io::Write;
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("w.collab.sock");
        {
            let s = socket.clone();
            std::thread::spawn(move || {
                let _ = relay_serve(&s);
            });
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while !crate::session::is_alive(&socket) {
            assert!(Instant::now() < deadline, "relay never came up");
            std::thread::sleep(Duration::from_millis(10));
        }
        // A connects and never reads a byte.
        let _a = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        // C drains everything, watching for the marker frame.
        let mut c = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        let (found_tx, found_rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            use crate::session_host::{Frame, FrameReader};
            let mut reader = FrameReader::new();
            let mut buf = [0u8; 16384];
            loop {
                let n = match c.read(&mut buf) {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                };
                for frame in reader.push(&buf[..n]) {
                    if matches!(&frame, Frame::Bytes(p) if p.as_slice() == b"MARKER") {
                        let _ = found_tx.send(());
                        return;
                    }
                }
            }
        });
        // B floods well past every kernel buffer (wedging the relay's
        // writes to A), then sends the marker.
        let mut b = std::os::unix::net::UnixStream::connect(&socket).unwrap();
        b.set_nonblocking(true).unwrap();
        let mut push = |bytes: &[u8]| {
            let mut written = 0;
            let deadline = Instant::now() + Duration::from_secs(20);
            while written < bytes.len() {
                assert!(
                    Instant::now() < deadline,
                    "sender starved: the relay is wedged on the peer that never reads"
                );
                match b.write(&bytes[written..]) {
                    Ok(n) => written += n,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                    Err(e) => panic!("sender failed: {e}"),
                }
            }
        };
        let frame = crate::session_host::encode_bytes_frame(&[0u8; 4096]);
        for _ in 0..256 {
            push(&frame);
        }
        push(&crate::session_host::encode_bytes_frame(b"MARKER"));
        assert!(
            found_rx.recv_timeout(Duration::from_secs(10)).is_ok(),
            "the marker never reached the healthy peer: the relay is wedged"
        );
    }

    /// A collab relay must stay alive while any client is connected, survive a
    /// brief disconnect inside its idle grace period, and then unlink its
    /// socket and exit once idle past the grace period (#1099).
    #[test]
    fn relay_exits_and_unlinks_socket_after_idle_grace() {
        use std::os::unix::net::UnixStream;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("idle.collab.sock");
        let s = socket.clone();
        let handle = std::thread::spawn(move || {
            relay_serve_with(
                &s,
                RelayConfig {
                    idle_timeout: Duration::from_millis(200),
                    binary_check_interval: Duration::from_millis(25),
                    stale_probe_grace: Duration::from_millis(50),
                    binary_watch: None,
                },
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        let client_a = loop {
            if let Ok(stream) = UnixStream::connect(&socket) {
                break stream;
            }
            assert!(Instant::now() < deadline, "relay never came up");
            std::thread::sleep(Duration::from_millis(10));
        };

        // Stay connected well past `idle_timeout`: the relay must stay up.
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            !handle.is_finished(),
            "relay must not exit while a participant is still connected"
        );
        drop(client_a);

        // Reconnect inside the grace period: resets the idle countdown.
        std::thread::sleep(Duration::from_millis(60));
        let client_b = UnixStream::connect(&socket)
            .expect("relay should still accept a reconnect inside its grace period");
        std::thread::sleep(Duration::from_millis(250));
        assert!(
            !handle.is_finished(),
            "reconnected participant must keep the relay alive"
        );
        drop(client_b);

        // Once the last participant leaves and the grace elapses, the relay
        // exits and cleans up its socket file.
        let exit_deadline = Instant::now() + Duration::from_secs(5);
        while !handle.is_finished() {
            assert!(
                Instant::now() < exit_deadline,
                "relay did not exit after becoming idle"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
        handle.join().unwrap().expect("relay exited cleanly");
        assert!(
            !socket.exists(),
            "relay must unlink its socket before exiting"
        );
    }

    /// When the croft binary on disk is replaced while a relay is idle, the
    /// relay exits promptly without waiting out the full idle grace; while a
    /// participant is connected it stays up and exits as soon as that
    /// participant leaves (#1099).
    #[test]
    fn relay_exits_promptly_when_binary_is_replaced() {
        use std::os::unix::net::UnixStream;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("croft-bin");
        std::fs::write(&fake_bin, b"v1").unwrap();
        let start_id = path_identity(&fake_bin).unwrap();
        let socket = dir.path().join("stale.collab.sock");

        let s = socket.clone();
        let bin = fake_bin.clone();
        let handle = std::thread::spawn(move || {
            relay_serve_with(
                &s,
                RelayConfig {
                    // Long enough that normal idle timeout cannot mask stale exit.
                    idle_timeout: Duration::from_secs(30),
                    binary_check_interval: Duration::from_millis(20),
                    stale_probe_grace: Duration::from_millis(50),
                    binary_watch: Some((bin, start_id)),
                },
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut client = loop {
            if let Ok(stream) = UnixStream::connect(&socket) {
                break stream;
            }
            assert!(Instant::now() < deadline, "relay never came up");
            std::thread::sleep(Duration::from_millis(10));
        };
        // Send a framed payload so this peer is unambiguously a real client.
        client
            .write_all(&CollabMsg::OwnerHere {}.encode())
            .expect("write frame");

        // Replace the binary atomically via rename (new inode, same path).
        let replacement = dir.path().join("croft-bin.new");
        std::fs::write(&replacement, b"v2").unwrap();
        std::fs::rename(&replacement, &fake_bin).unwrap();

        // Active participant must not be kicked mid-session.
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            !handle.is_finished(),
            "stale relay must keep serving active participants until they leave"
        );

        // As soon as the last participant leaves, exit immediately instead of
        // waiting out the 30s idle grace.
        drop(client);
        let exit_deadline = Instant::now() + Duration::from_secs(3);
        while !handle.is_finished() {
            assert!(
                Instant::now() < exit_deadline,
                "stale relay should exit immediately once its last client disconnects"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
        handle.join().unwrap().expect("stale relay exited cleanly");
        assert!(
            !socket.exists(),
            "stale relay must unlink its socket before exiting"
        );
    }

    /// An idle relay whose binary is replaced exits promptly even if no
    /// participant ever reconnects (#1099).
    #[test]
    fn idle_relay_exits_promptly_when_binary_is_replaced() {
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("croft-bin");
        std::fs::write(&fake_bin, b"v1").unwrap();
        let start_id = path_identity(&fake_bin).unwrap();
        let socket = dir.path().join("idle-stale.collab.sock");

        let s = socket.clone();
        let bin = fake_bin.clone();
        let handle = std::thread::spawn(move || {
            relay_serve_with(
                &s,
                RelayConfig {
                    idle_timeout: Duration::from_secs(30),
                    binary_check_interval: Duration::from_millis(20),
                    stale_probe_grace: Duration::from_millis(50),
                    binary_watch: Some((bin, start_id)),
                },
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while !socket.exists() {
            assert!(Instant::now() < deadline, "relay never bound");
            std::thread::sleep(Duration::from_millis(10));
        }

        let replacement = dir.path().join("croft-bin.new");
        std::fs::write(&replacement, b"v2").unwrap();
        std::fs::rename(&replacement, &fake_bin).unwrap();

        let exit_deadline = Instant::now() + Duration::from_secs(3);
        while !handle.is_finished() {
            assert!(
                Instant::now() < exit_deadline,
                "idle relay did not exit promptly after binary replacement"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
        handle
            .join()
            .unwrap()
            .expect("idle stale relay exited cleanly");
        assert!(
            !socket.exists(),
            "idle stale relay must unlink its socket before exiting"
        );
    }

    /// Regression (#1099 review): if the binary is replaced between periodic
    /// checks and a zero-byte liveness probe (`ensure_relay`) disconnects
    /// before `binary_stale` flips true, its wake triggers the binary check
    /// but must still honour `stale_probe_grace` so the caller's real
    /// connection succeeds instead of racing an immediate unlink.
    #[test]
    fn probe_before_binary_check_keeps_grace_for_following_client() {
        use std::os::unix::net::UnixStream;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let fake_bin = dir.path().join("croft-bin");
        std::fs::write(&fake_bin, b"v1").unwrap();
        let start_id = path_identity(&fake_bin).unwrap();
        let socket = dir.path().join("probe-race.collab.sock");

        let s = socket.clone();
        let bin = fake_bin.clone();
        let handle = std::thread::spawn(move || {
            relay_serve_with(
                &s,
                RelayConfig {
                    idle_timeout: Duration::from_secs(30),
                    // Very long check interval so only the probe's wake checks
                    // the binary before the client connects.
                    binary_check_interval: Duration::from_secs(30),
                    stale_probe_grace: Duration::from_millis(400),
                    binary_watch: Some((bin, start_id)),
                },
            )
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        while !socket.exists() {
            assert!(Instant::now() < deadline, "relay never bound");
            std::thread::sleep(Duration::from_millis(10));
        }

        // Replace binary while binary_stale is still false, then run a
        // zero-byte liveness probe (just like `ensure_relay`).
        let replacement = dir.path().join("croft-bin.new");
        std::fs::write(&replacement, b"v2").unwrap();
        std::fs::rename(&replacement, &fake_bin).unwrap();
        assert!(crate::session::is_alive(&socket));

        // Give the probe's wake time to run the binary check and flip
        // `binary_stale = true`, still well inside `stale_probe_grace`.
        std::thread::sleep(Duration::from_millis(80));
        assert!(
            !handle.is_finished(),
            "stale relay must keep stale_probe_grace after a pre-staleness probe"
        );
        let mut client =
            UnixStream::connect(&socket).expect("real client connects during probe grace");
        client
            .write_all(&CollabMsg::OwnerHere {}.encode())
            .expect("client writes frame");

        // Once the real client leaves, the stale relay exits promptly.
        drop(client);
        let exit_deadline = Instant::now() + Duration::from_secs(3);
        while !handle.is_finished() {
            assert!(
                Instant::now() < exit_deadline,
                "stale relay should exit promptly once real client leaves"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
        handle.join().unwrap().expect("relay exited cleanly");
        assert!(!socket.exists());
    }

    #[test]
    fn a_probe_before_the_last_participant_leaves_reserves_its_grace() {
        use std::os::unix::net::UnixStream;
        use std::sync::{Arc, Mutex};
        use std::time::Duration;
        let (probe, rx) = UnixStream::pair().unwrap();
        let me = Arc::new(Mutex::new(rx.try_clone().unwrap()));
        let (peer, _participant) = UnixStream::pair().unwrap();
        let state = Arc::new(Mutex::new(RelayState {
            clients: vec![me.clone(), Arc::new(Mutex::new(peer))],
            empty_since: None,
            binary_stale: true,
            probe_until: None,
        }));
        let (_wake_rx, wake_tx) = UnixStream::pair().unwrap();
        drop(probe);
        relay_client(rx, &me, &state, &Arc::new(wake_tx), Duration::from_secs(2));
        let st = state.lock().unwrap();
        assert_eq!(st.clients.len(), 1);
        assert!(st.empty_since.is_none());
        assert!(st.probe_until.is_some());
    }

    /// Regression (#1099 review): `probe_relay_alive` acquires a shared
    /// `bind.lock`, so it cannot probe true in the window between
    /// `try_shutdown_relay`'s final `accept()` drain and its socket unlink.
    /// The probe never waits for the lock. During shutdown it reports the
    /// relay as unavailable even while the socket still accepts.
    #[test]
    fn probe_relay_alive_coordinates_with_shutdown_under_bind_lock() {
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        use std::os::unix::net::UnixStream;
        use std::time::Duration;

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("lock-race.collab.sock");
        let raw_listener = crate::session::bind_socket_0600(&socket).unwrap();
        raw_listener.set_nonblocking(true).unwrap();
        let socket_id = path_identity(&socket);
        let mut listener = Some(raw_listener);
        let (_wake_rx, wake_tx) = UnixStream::pair().unwrap();
        let wake_tx = std::sync::Arc::new(wake_tx);
        let state = std::sync::Arc::new(std::sync::Mutex::new(RelayState {
            clients: Vec::new(),
            empty_since: Some(std::time::Instant::now()),
            binary_stale: true,
            probe_until: None,
        }));

        // 1. A probe that completes before shutdown takes `LOCK_EX` queues a
        // connection that forces `try_shutdown_relay` to abort exit.
        assert!(probe_relay_alive(&socket));
        assert!(
            !try_shutdown_relay(
                &socket,
                socket_id,
                &mut listener,
                &state,
                &wake_tx,
                Duration::from_millis(200),
            ),
            "shutdown must abort after observing a probe queued before LOCK_EX"
        );
        assert!(
            socket.exists(),
            "aborted shutdown must keep socket in place"
        );

        // Drain the admitted probe client so shutdown can proceed on the next call.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !state.lock().unwrap().clients.is_empty() {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }

        // 2. While shutdown holds `LOCK_EX` (drained, socket not yet unlinked),
        // `probe_relay_alive` answers false at once instead of waiting for it
        // or racing the unlink.
        let lock_file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(socket.with_extension("bind.lock"))
            .unwrap();
        // SAFETY: `lock_file` is a valid open descriptor owned by this scope.
        assert_eq!(
            unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX) },
            0
        );

        assert!(
            crate::session::is_alive(&socket),
            "precondition: the socket still accepts mid-shutdown"
        );
        // On a thread, so a probe that waits for the lock fails this test
        // instead of hanging it.
        let (tx, rx) = std::sync::mpsc::channel();
        let sock_for_probe = socket.clone();
        std::thread::spawn(move || {
            let _ = tx.send(probe_relay_alive(&sock_for_probe));
        });
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(false),
            "probe_relay_alive must answer \"not alive\" without waiting while \
             bind.lock is held exclusively"
        );
        // The queued zero-byte connect from the precondition above is the only
        // thing in the backlog; the probe added none.
        let mut queued = 0;
        while listener.as_ref().unwrap().accept().is_ok() {
            queued += 1;
        }
        assert_eq!(queued, 1, "a refused probe must not connect");

        let _ = std::fs::remove_file(&socket);
        let _ = listener.take();
        drop(lock_file);

        assert!(
            !probe_relay_alive(&socket),
            "after shutdown the probe observes the socket dead"
        );
    }

    /// A relay that hangs up must be visible: EOF on the drain marks the
    /// channel dead and the session disconnected, so the app can drop it
    /// and reconnect. EOF used to read exactly like an idle socket, so a
    /// guest kept typing into a buffer whose ops reached nobody — with
    /// saves still gated, the work existed only in RAM.
    #[test]
    fn a_dead_relay_marks_the_session_disconnected() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("dead.collab.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let mut session = CollabSession::new(
            CollabChannel::connect(&socket, CollabRole::Guest).expect("connects"),
            String::from("guest"),
        );
        let (peer, _) = listener.accept().unwrap();
        let _ = session.poll(|_| None);
        assert!(
            !session.disconnected(),
            "a healthy idle channel must not read as dead"
        );
        drop(peer); // the relay dies
        // The hangup is the KERNEL's to deliver: on a loaded box a single
        // nonblocking poll can land before the EOF is readable and observe
        // nothing (#125, twice on CI). Poll until the latch flips or a real
        // deadline passes — the state-gated wait #109/#110 established.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !session.disconnected() && std::time::Instant::now() < deadline {
            let _ = session.poll(|_| None);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            session.disconnected(),
            "EOF from the relay must mark the session disconnected"
        );
    }

    /// A timed-out bootstrap is a latch, not a moment: the app's tick
    /// re-requests any open file that is neither live nor bootstrapping, so
    /// a timeout that merely forgot the file sent the guest straight back
    /// into the 3s input gate, forever — unable to ever type or save. After
    /// the give-up, request_file must be a no-op; only an explicit rejoin
    /// (the collab agent's collab_open retry) re-arms the bootstrap.
    #[test]
    fn a_timed_out_file_stays_local_only_through_re_requests() {
        let (_dir, _owner, mut guest) = session_pair();
        guest.request_file("src/f.rs");
        let deadline =
            std::time::Instant::now() + BOOTSTRAP_TIMEOUT + std::time::Duration::from_secs(3);
        loop {
            let events = guest.poll(|_| None);
            if events
                .iter()
                .any(|e| matches!(e, CollabEvent::BootstrapTimedOut { .. }))
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "bootstrap never timed out"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(!guest.is_bootstrapping("src/f.rs"));
        assert!(!guest.is_live("src/f.rs"));
        // The app tick re-requests unshared open files: a no-op now.
        guest.request_file("src/f.rs");
        assert!(
            !guest.is_bootstrapping("src/f.rs"),
            "a re-request after the give-up must not re-arm the input gate"
        );
        assert!(guest.is_local_only("src/f.rs"));
        // An explicit rejoin starts a fresh bootstrap.
        guest.rejoin_file("src/f.rs");
        assert!(guest.is_bootstrapping("src/f.rs"));
    }

    /// An unanswered resend backs off (a guest cannot tell a lost request
    /// from a large reply still arriving, and a fixed 500ms cadence made
    /// the owner re-serialize the whole document while a slow snapshot was
    /// already in flight) - but the backoff is capped so the schedule still
    /// fits inside [`BOOTSTRAP_TIMEOUT`]. Unbounded doubling put the third
    /// resend past the deadline: an owner whose relay connection registered
    /// between 1.5s and 3s was never re-asked, and the guest silently
    /// degraded that file to local-only editing.
    #[test]
    fn snapshot_resend_backs_off_but_stays_inside_the_bootstrap_window() {
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s.collab.sock");
        {
            let s = socket.clone();
            std::thread::spawn(move || {
                let _ = relay_serve(&s);
            });
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut guest = loop {
            if let Some(ch) = CollabChannel::connect(&socket, CollabRole::Guest) {
                break CollabSession::new(ch, "guest".into());
            }
            assert!(Instant::now() < deadline, "relay never came up");
            std::thread::sleep(Duration::from_millis(10));
        };
        guest.request_file("src/f.rs");
        // Fire three resends back to back (pulling the timer into the past
        // each time) and read how far out each one rescheduled itself.
        let mut waits: Vec<Duration> = Vec::new();
        for _ in 0..3 {
            {
                let Some(DocState::Bootstrapping {
                    resend_at,
                    deadline,
                    ..
                }) = guest.docs.get_mut("src/f.rs")
                else {
                    panic!("guest must still be bootstrapping");
                };
                *resend_at = Instant::now() - Duration::from_millis(1);
                *deadline = Instant::now() + Duration::from_secs(60);
            }
            let _ = guest.poll(|_| None);
            let Some(DocState::Bootstrapping { resend_at, .. }) = guest.docs.get("src/f.rs") else {
                panic!("guest must still be bootstrapping");
            };
            waits.push(resend_at.saturating_duration_since(Instant::now()));
        }
        assert!(
            waits[0] > SNAPSHOT_RESEND,
            "an unanswered resend must back off past the initial cadence, got {waits:?}"
        );
        for w in &waits {
            assert!(
                *w <= Duration::from_secs(1),
                "the backoff must cap at 1s so every resend fits inside the \
                 bootstrap window, got {waits:?}"
            );
        }
        // And the capped schedule provably fits: initial wait plus two
        // capped waits still lands the third resend before the deadline.
        assert!(
            SNAPSHOT_RESEND + Duration::from_secs(2) < BOOTSTRAP_TIMEOUT,
            "the resend schedule no longer fits inside BOOTSTRAP_TIMEOUT"
        );
    }

    /// A SnapshotRequest broadcast before the owner is reachable is not
    /// lost for good: the relay has no replay, so the guest must re-send
    /// while bootstrapping and an owner that appears moments later still
    /// answers.
    #[test]
    fn guest_resends_snapshot_request_until_an_owner_answers() {
        use std::time::{Duration, Instant};
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("s.collab.sock");
        {
            let s = socket.clone();
            std::thread::spawn(move || {
                let _ = relay_serve(&s);
            });
        }
        // A registered observer proves when the relay has actually
        // broadcast the request (frames broadcast when the relay reads
        // them, not when the guest writes them).
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut observer = loop {
            if let Some(ch) = CollabChannel::connect(&socket, CollabRole::Guest) {
                break ch;
            }
            assert!(Instant::now() < deadline, "relay never came up");
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut guest = CollabSession::new(
            CollabChannel::connect(&socket, CollabRole::Guest).expect("guest connects"),
            "guest".into(),
        );
        guest.request_file("src/f.rs");
        // Once the observer sees the request, the broadcast is over — and
        // no owner was connected to receive it. That copy is gone forever.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !observer
            .drain()
            .iter()
            .any(|m| matches!(m, CollabMsg::SnapshotRequest { .. }))
        {
            assert!(Instant::now() < deadline, "relay never broadcast");
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut owner = CollabSession::new(
            CollabChannel::connect(&socket, CollabRole::Owner).expect("owner connects"),
            "owner".into(),
        );
        let (_, ge) = pump(&mut owner, &mut guest, "hello world", |_, ge| {
            ge.iter().any(|e| {
                matches!(
                    e,
                    CollabEvent::Bootstrapped { .. } | CollabEvent::BootstrapTimedOut { .. }
                )
            })
        });
        assert!(
            ge.iter()
                .any(|e| matches!(e, CollabEvent::Bootstrapped { .. })),
            "guest gave up instead of re-sending: {ge:?}"
        );
    }

    /// End-to-end transport: two participants connected through the relay
    /// exchange an op and converge, with the relay never inspecting it.
    #[test]
    fn ops_converge_through_the_relay() {
        use crate::session_host::{Frame, FrameReader};
        use std::io::{Read, Write};
        use std::os::unix::net::UnixStream;
        use std::time::{Duration, Instant};

        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("c.collab.sock");
        {
            let s = socket.clone();
            std::thread::spawn(move || {
                let _ = relay_serve(&s);
            });
        }
        // Wait for the relay to bind.
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut ca = loop {
            if let Ok(s) = UnixStream::connect(&socket) {
                break s;
            }
            assert!(Instant::now() < deadline, "relay never came up");
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut cb = UnixStream::connect(&socket).expect("second client connects");
        ca.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        cb.set_read_timeout(Some(Duration::from_secs(5))).unwrap();

        let mut a = CollabDoc::new(1, "abc");
        let mut b = a.fork(2);

        // Read framed envelopes off a stream until one arrives.
        fn read_envelope(stream: &mut UnixStream, reader: &mut FrameReader) -> Envelope {
            let mut buf = [0u8; 4096];
            loop {
                let n = stream.read(&mut buf).expect("relay delivers a frame");
                for frame in reader.push(&buf[..n]) {
                    if let Frame::Bytes(payload) = frame {
                        return serde_json::from_slice(&payload).unwrap();
                    }
                }
            }
        }
        let mut reader_a = FrameReader::new();
        let mut reader_b = FrameReader::new();

        // B edits first and A waits for the forwarded frame: `connect`
        // returning does not mean the accept loop has registered a client
        // yet, but A *receiving* B's envelope proves both ends are
        // registered (B to be forwarded from, A to be forwarded to), so
        // A's own send below cannot fall into the registration window.
        let op_b = b.local_insert(0, "Y"); // b: "Yabc"
        cb.write_all(
            &Envelope {
                file: "f.rs".into(),
                site: 2,
                op: op_b,
                doc: 0,
            }
            .encode(),
        )
        .unwrap();
        a.apply_remote(&read_envelope(&mut ca, &mut reader_a).op);
        assert_eq!(a.text(), "Yabc");

        // Now the reverse direction: A edits, B integrates, both converge.
        let op_a = a.local_insert(4, "Z"); // a: "YabcZ"
        ca.write_all(
            &Envelope {
                file: "f.rs".into(),
                site: 1,
                op: op_a,
                doc: 0,
            }
            .encode(),
        )
        .unwrap();
        let got = read_envelope(&mut cb, &mut reader_b);
        b.apply_remote(&got.op);

        assert_eq!(got.file, "f.rs");
        assert_eq!(b.text(), a.text());
        assert_eq!(b.text(), "YabcZ");
    }

    /// #1382: re-keying on rename preserves live docs for single files and
    /// folder moves, and routes in-flight ops keyed by the old path into the
    /// renamed document instead of dropping them.
    #[test]
    fn collab_rename_rekeys_docs_folders_and_in_flight_ops() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = tmp.path().join("collab.sock");
        let s = sock.clone();
        std::thread::spawn(move || {
            let _ = relay_serve(&s);
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !crate::session::is_alive(&sock) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let mut owner = CollabSession::new(
            CollabChannel::connect(&sock, CollabRole::Owner).unwrap(),
            "owner".into(),
        );
        let mut guest = CollabSession::new(
            CollabChannel::connect(&sock, CollabRole::Guest).unwrap(),
            "guest".into(),
        );
        guest.request_file("dir/a.txt");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !guest.is_live("dir/a.txt") {
            assert!(std::time::Instant::now() < deadline);
            owner.poll(|f| (f == "dir/a.txt").then(|| String::from("hello")));
            guest.poll(|_| None);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        // Owner renames the containing folder `dir` -> `pkg` before the guest
        // polls the rename; guest sends an in-flight edit under `dir/a.txt`.
        owner.rename_path("dir", "pkg");
        assert!(!owner.is_live("dir/a.txt"));
        assert!(owner.is_live("pkg/a.txt"));

        assert_eq!(owner.known_doc_final_newline("dir/a.txt"), None);
        assert!(owner.doc_final_newline("pkg/a.txt"));
        guest.set_doc_final_newline("dir/a.txt", false);
        assert!(guest.local_change("dir/a.txt", "hello world"));

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut guest_saw_rename = false;
        while !(guest_saw_rename && owner.doc_text("pkg/a.txt") == Some("hello world")) {
            assert!(std::time::Instant::now() < deadline);
            owner.poll(|_| None);
            for ev in guest.poll(|_| None) {
                if matches!(ev, CollabEvent::Renamed { ref from, ref to } if from == "dir" && to == "pkg")
                {
                    guest_saw_rename = true;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!owner.doc_final_newline("pkg/a.txt"));
        assert!(!guest.doc_final_newline("pkg/a.txt"));
        assert!(guest.is_live("pkg/a.txt"));
        assert!(!guest.is_live("dir/a.txt"));

        // Follow-up file rename `pkg/a.txt` -> `pkg/b.txt`: edits flow both ways.
        owner.rename_path("pkg/a.txt", "pkg/b.txt");
        assert!(owner.local_change("pkg/b.txt", "owner + hello world"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while guest.doc_text("pkg/b.txt") != Some("owner + hello world") {
            assert!(std::time::Instant::now() < deadline);
            owner.poll(|_| None);
            guest.poll(|_| None);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// A relay on a fresh socket, and a session of `role` connected to it.
    fn relay_for_test(dir: &std::path::Path) -> std::path::PathBuf {
        let sock = dir.join("collab.sock");
        let s = sock.clone();
        std::thread::spawn(move || {
            let _ = relay_serve(&s);
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !crate::session::is_alive(&sock) {
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        sock
    }

    fn session_on(sock: &std::path::Path, role: CollabRole, name: &str) -> CollabSession {
        CollabSession::new(
            CollabChannel::connect(sock, role).unwrap(),
            name.to_string(),
        )
    }

    /// #1382: a path that a renamed file left behind can be taken by a new
    /// file, and edits never cross between the two. An edit a guest sent to
    /// the renamed file under its old path, before it heard of the rename,
    /// lands in the renamed file on the owner, not in the new file at that
    /// path; and edits to the new file never land in the renamed one on a
    /// guest that still has it open.
    #[test]
    fn edits_never_cross_between_a_renamed_file_and_a_new_one_at_its_old_path() {
        let tmp = tempfile::tempdir().unwrap();
        let sock = relay_for_test(tmp.path());
        let mut owner = session_on(&sock, CollabRole::Owner, "owner");
        let mut g1 = session_on(&sock, CollabRole::Guest, "g1");
        let mut g2 = session_on(&sock, CollabRole::Guest, "g2");
        let settle = |what: &str, done: &mut dyn FnMut() -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !done() {
                assert!(std::time::Instant::now() < deadline, "{what}");
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };

        g1.request_file("a.txt");
        settle("g1 shares a.txt", &mut || {
            owner.poll(|f| (f == "a.txt").then(|| String::from("hello")));
            g1.poll(|_| None);
            g2.poll(|_| None);
            g1.is_live("a.txt")
        });

        // The owner renames it, and a new a.txt is shared with g2 before g1
        // has heard of the rename.
        owner.rename_path("a.txt", "b.txt");
        let mut g2_heard = false;
        settle("g2 hears of the rename", &mut || {
            g2_heard |= g2
                .poll(|_| None)
                .iter()
                .any(|event| matches!(event, CollabEvent::Renamed { .. }));
            g2_heard
        });
        g2.request_file("a.txt");
        settle("g2 shares the new a.txt", &mut || {
            owner.poll(|f| (f == "a.txt").then(|| String::from("fresh")));
            g2.poll(|_| None);
            g2.is_live("a.txt")
        });
        assert!(
            g1.local_change("a.txt", "hello g1"),
            "sent under the old path"
        );
        assert!(g2.local_change("a.txt", "fresh g2"));

        settle("every edit lands where it belongs", &mut || {
            owner.poll(|_| None);
            g1.poll(|_| None);
            g2.poll(|_| None);
            owner.doc_text("b.txt") == Some("hello g1")
                && owner.doc_text("a.txt") == Some("fresh g2")
                && g1.is_live("b.txt")
        });
        // Anything still in flight lands too.
        for _ in 0..20 {
            owner.poll(|_| None);
            g1.poll(|_| None);
            g2.poll(|_| None);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(owner.doc_text("b.txt"), Some("hello g1"));
        assert_eq!(owner.doc_text("a.txt"), Some("fresh g2"));
        assert_eq!(g1.doc_text("b.txt"), Some("hello g1"), "no g2 edit in it");
        assert_eq!(g2.doc_text("a.txt"), Some("fresh g2"), "no g1 edit in it");
    }

    /// #1382: a guest that hears its snapshot and then the file's rename in
    /// one poll is told of the rename first, and of the bootstrap under the
    /// new path, where its document now is: handled the other way round,
    /// the app replayed a reconnecting guest's offline edits against the old
    /// path, which had no document any more, and they were lost.
    #[test]
    fn a_rename_heard_with_a_snapshot_is_reported_before_it() {
        use std::io::{Read as _, Write as _};
        let (guest_end, mut owner_end) = std::os::unix::net::UnixStream::pair().unwrap();
        guest_end.set_nonblocking(true).unwrap();
        owner_end
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .unwrap();
        let mut guest = CollabSession::new(
            CollabChannel {
                stream: guest_end,
                reader: crate::session_host::FrameReader::new(),
                role: CollabRole::Guest,
                dead: false,
            },
            String::from("guest"),
        );
        guest.request_file("dir/a.txt");
        let mut reader = crate::session_host::FrameReader::new();
        let mut buf = [0u8; 4096];
        let nonce = 'read: loop {
            let n = owner_end.read(&mut buf).expect("the request arrives");
            for frame in reader.push(&buf[..n]) {
                if let crate::session_host::Frame::Bytes(payload) = frame
                    && let Ok(CollabMsg::SnapshotRequest { nonce, .. }) =
                        serde_json::from_slice(&payload)
                {
                    break 'read nonce;
                }
            }
        };
        let doc = CollabDoc::new(OWNER_SITE, "hello").with_instance(7);
        for msg in [
            CollabMsg::SnapshotReply {
                file: String::from("dir/a.txt"),
                nonce,
                assigned_site: 2,
                text: doc.text().to_string(),
                replica: doc.encode(),
                doc: doc.instance(),
                final_newline: true,
                final_newline_stamp: MetaStamp::default(),
            },
            CollabMsg::Renamed {
                from: String::from("dir"),
                to: String::from("pkg"),
            },
        ] {
            owner_end.write_all(&msg.encode()).unwrap();
        }

        let events = guest.poll(|_| None);
        let order: Vec<String> = events
            .iter()
            .map(|event| match event {
                CollabEvent::Renamed { from, to } => format!("renamed {from} -> {to}"),
                CollabEvent::Bootstrapped { file, .. } => format!("bootstrapped {file}"),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(
            order,
            ["renamed dir -> pkg", "bootstrapped pkg/a.txt"],
            "one poll, rename first"
        );
        assert!(guest.local_change("pkg/a.txt", "hello offline"));
    }

    /// #1098: a `DocMeta` that arrives while a guest is bootstrapping is
    /// weighed against the `SnapshotReply` by stamp: one set after the
    /// snapshot was taken survives adoption, and one set before it does not
    /// overwrite the snapshot's newer flag.
    #[test]
    fn bootstrap_reconciles_racing_doc_meta_over_stale_snapshot_flag() {
        use crate::session_host::{Frame, FrameReader};
        use std::os::unix::net::UnixStream;
        use std::time::{Duration, Instant};

        /// Ask for `file` and read the request's nonce off `peer`. The relay
        /// may register `peer` after the first request went out (`connect`
        /// returns before the accept loop adds it), so the guest is polled
        /// while waiting: that re-sends the request, as a real guest does.
        fn request_nonce(
            guest: &mut CollabSession,
            peer: &mut UnixStream,
            reader: &mut FrameReader,
            file: &str,
        ) -> u64 {
            guest.request_file(file);
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut buf = [0u8; 4096];
            loop {
                assert!(
                    Instant::now() < deadline,
                    "{file}: no request reached the peer"
                );
                guest.poll(|_| None);
                let n = match peer.read(&mut buf) {
                    Ok(0) => panic!("relay closed the peer"),
                    Ok(n) => n,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) =>
                    {
                        continue;
                    }
                    Err(e) => panic!("peer read failed: {e}"),
                };
                for frame in reader.push(&buf[..n]) {
                    if let Frame::Bytes(payload) = frame
                        && let Ok(CollabMsg::SnapshotRequest { file: asked, nonce }) =
                            serde_json::from_slice(&payload)
                        && asked == file
                    {
                        return nonce;
                    }
                }
            }
        }

        /// Poll the guest until `file` is live.
        fn await_bootstrap(guest: &mut CollabSession, file: &str) {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !guest.is_live(file) {
                assert!(
                    Instant::now() < deadline,
                    "{file}: guest never bootstrapped"
                );
                guest.poll(|_| None);
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("r.sock");
        let s = sock.clone();
        std::thread::spawn(move || {
            let _ = relay_serve(&s);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        while !sock.exists() {
            assert!(Instant::now() < deadline, "relay never bound");
            std::thread::sleep(Duration::from_millis(10));
        }

        let mut guest = CollabSession::new(
            CollabChannel::connect(&sock, CollabRole::Guest).expect("guest connects"),
            String::from("guest"),
        );
        // `peer` stands in for the owner.
        let mut peer = UnixStream::connect(&sock).unwrap();
        peer.set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        let mut reader = FrameReader::new();
        let snap_doc = CollabDoc::new(OWNER_SITE, "\n");
        let reply =
            |file: &str, nonce: u64, final_newline: bool, version: u64| CollabMsg::SnapshotReply {
                file: file.to_string(),
                nonce,
                assigned_site: 2,
                text: snap_doc.text().to_string(),
                replica: snap_doc.encode(),
                doc: 0,
                final_newline,
                final_newline_stamp: MetaStamp {
                    version,
                    site: OWNER_SITE,
                },
            };
        let meta = |file: &str, final_newline: bool, version: u64| CollabMsg::DocMeta {
            doc: 0,
            file: file.to_string(),
            final_newline,
            stamp: MetaStamp {
                version,
                site: OWNER_SITE,
            },
        };

        // A change made after the snapshot was taken races ahead of it.
        let nonce = request_nonce(&mut guest, &mut peer, &mut reader, "newer.txt");
        peer.write_all(&meta("newer.txt", false, 2).encode())
            .unwrap();
        peer.write_all(&reply("newer.txt", nonce, true, 1).encode())
            .unwrap();
        await_bootstrap(&mut guest, "newer.txt");
        assert!(
            !guest.doc_final_newline("newer.txt"),
            "a DocMeta stamped after the snapshot must survive its adoption"
        );

        // A change the snapshot already superseded arrives before it.
        let nonce = request_nonce(&mut guest, &mut peer, &mut reader, "older.txt");
        peer.write_all(&meta("older.txt", false, 1).encode())
            .unwrap();
        peer.write_all(&reply("older.txt", nonce, true, 2).encode())
            .unwrap();
        await_bootstrap(&mut guest, "older.txt");
        assert!(
            guest.doc_final_newline("older.txt"),
            "a DocMeta stamped before the snapshot must not overwrite its newer flag"
        );
    }

    /// #1098: concurrent `final_newline` changes settle on the same
    /// value for every participant. The owner removes and restores the
    /// final newline while the guest, before seeing either, clears it; each
    /// side receives the other's changes after making its own. Taking the
    /// last message received left the owner on `false` and the guest on
    /// `true` for good, so they saved and read the file differently.
    #[test]
    fn concurrent_final_newline_changes_converge_on_one_value() {
        let (_dir, mut owner, mut guest) = session_pair();
        guest.request_file("f.txt");
        pump(&mut owner, &mut guest, "a", |_, ge| {
            ge.iter()
                .any(|e| matches!(e, CollabEvent::Bootstrapped { .. }))
        });
        assert!(owner.doc_final_newline("f.txt") && guest.doc_final_newline("f.txt"));

        owner.set_doc_final_newline("f.txt", false);
        owner.set_doc_final_newline("f.txt", true);
        guest.set_doc_final_newline("f.txt", false);
        // A caret sent after the changes arrives after them, so seeing each
        // other's caret means each side has taken in the other's changes.
        owner.send_caret("f.txt", 0, 0);
        guest.send_caret("f.txt", 0, 0);
        let caret = |events: &[CollabEvent]| {
            events
                .iter()
                .any(|e| matches!(e, CollabEvent::Caret { .. }))
        };
        pump(&mut owner, &mut guest, "a", |oe, ge| caret(oe) && caret(ge));

        assert_eq!(
            owner.doc_final_newline("f.txt"),
            guest.doc_final_newline("f.txt"),
            "owner and guest must agree on the final newline"
        );
        assert!(
            owner.doc_final_newline("f.txt"),
            "the owner's restore was made after more changes than the guest's clear had seen"
        );
    }
}
