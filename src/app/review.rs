//! Pull-request review tabs (fetching with gh, viewed marks, checks, per-file diffs,
//! worktree checkout) and the comment boxes in the editor: review threads, navigator
//! notes and sticky notes.

use super::*;

/// Pull-request review's own state: the comment boxes and the review being
/// written, the export and submit jobs, the pull request a review tab is
/// on, and the `gh` reads and writes of its checks, viewed marks and
/// checkout.
pub(super) struct ReviewState {
    /// Review threads loaded onto a file, as `(the file, its threads)` (#366).
    ///
    /// A SEPARATE field from `editor.comment_boxes`, which the render loop
    /// rebuilds from `navigator_notes` on every frame — assigning review
    /// threads there directly meant they were wiped before the user saw
    /// one, while the status line still reported having loaded them.
    ///
    /// Keyed by PATH because the merge runs on every frame: keyed only by
    /// "whatever was loaded last", one file's objections would hang off the
    /// next file's line numbers, against unrelated code. That is the harm
    /// `threads_are_filtered_to_the_file_being_viewed` prevents on the
    /// filter axis, and it re-enters through the lifetime axis if the boxes
    /// outlive the buffer they describe.
    ///
    /// Holds `Thread`s rather than finished `CommentBox`es so the geometry
    /// is derived against the LIVE buffer each frame. `box_line` clamps a
    /// box past the end back into view; computed once at load, that clamp
    /// goes stale the moment the user edits, and the box it was protecting
    /// becomes invisible again.
    pub(super) boxes: Option<(PathBuf, Vec<crate::review_threads::Thread>)>,
    /// Writing reviews (#366): comments not yet submitted and the PR they
    /// were written on, the PR last looked up as (repo root, number), each
    /// thread's GraphQL node id, the chosen verdict while its summary is
    /// typed, the `gh` to run, and where finished jobs report.
    pub(super) pending: Vec<crate::review_threads::PendingComment>,
    pub(super) pending_pr: Option<(PathBuf, String)>,
    /// The Submit Review or export in flight, as the `review-submit` job;
    /// another is refused while it runs, so the same comments are never
    /// posted twice. A job whose thread crashed no longer counts (#2578).
    pub(super) submit: Option<crate::jobs::Job<crate::review_ops::Outcome>>,
    /// Export to a PR (#368): the previewed comments and the navigator
    /// notes they came from, the sticky notes it would settle, and the
    /// prefix that marks the navigator's comments as AI-authored.
    pub(super) export: Option<(
        Vec<crate::review_threads::PendingComment>,
        Vec<u64>,
        Vec<crate::widgets::list_picker::ListRow>,
    )>,
    pub(super) export_sticky: Vec<String>,
    /// The PR the export preview named: posting goes there, even if a
    /// thread load answered for another PR in between.
    pub(super) export_pr: Option<(PathBuf, String)>,
    pub(super) ai_prefix: String,
    pub(super) pr: Option<(PathBuf, String)>,
    /// The branch checked out when `pr` was recorded: the number is
    /// reused only while it is still the branch, or a `gh pr checkout` of
    /// another PR sent comments to the old one.
    pub(super) pr_branch: Option<String>,
    pub(super) nodes: std::collections::HashMap<u64, String>,
    pub(super) verdict: Option<crate::review_threads::ReviewEvent>,
    pub(super) gh: String,
    /// The review tab's `gh` call in flight (#365): what it is for, and
    /// where its answer arrives.
    pub(super) pr_gh: Option<(PrGhJob, std::sync::mpsc::Receiver<Result<String, String>>)>,
    /// When the open review tab's checks were last re-read (#365).
    pub(super) pr_checks_polled: Option<std::time::Instant>,
    /// GitHub's viewed state being read for the review tab keyed by the
    /// first half (#365), and [`Self::pr_viewed_seq`] when the read began.
    pub(super) pr_viewed_fetch: Option<(String, u64, PrViewedRx)>,
    /// Viewed marks waiting to reach GitHub, sent one at a time so two
    /// quick toggles of one file arrive in order (#365).
    pub(super) pr_viewed_queue: std::collections::VecDeque<PrViewedWrite>,
    /// The viewed mutation in flight: its tab's key and file, and gh's
    /// answer.
    pub(super) pr_viewed_write: Option<(String, String, PrViewedWriteRx)>,
    /// A counter stamped on every viewed write when it is queued and when
    /// it finishes (#365).
    pub(super) pr_viewed_seq: u64,
    /// Each `(tab key, file)`'s latest stamp from [`Self::pr_viewed_seq`].
    /// A viewed-state read that began before a file's write settled may
    /// have seen GitHub before the write landed, so its answer does not
    /// overwrite that file. Kept on the app, not the review view, so a
    /// refresh that replaces the view keeps the protection.
    pub(super) pr_viewed_touched: std::collections::HashMap<(String, String), u64>,
    /// The pull request head review mode checked out (#365), removed again
    /// when review is left with nothing in it worth keeping.
    pub(super) pr_checkout: Option<PrCheckout>,
    /// A checkout still fetching: the PR number, and where the worktree
    /// path and commit (or git's refusal) arrive.
    pub(super) pr_checkout_rx: Option<(u64, PrCheckoutRx)>,
    pub(super) tx: std::sync::mpsc::Sender<crate::review_ops::Outcome>,
    pub(super) rx: std::sync::mpsc::Receiver<crate::review_ops::Outcome>,
}

impl ReviewState {
    /// No review, job or read yet; `ai_prefix` is the setting that marks an
    /// AI-written comment (#365).
    pub(super) fn new(ai_prefix: String) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        Self {
            boxes: None,
            pending: Vec::new(),
            pending_pr: None,
            submit: None,
            export: None,
            export_sticky: Vec::new(),
            export_pr: None,
            ai_prefix,
            pr: None,
            pr_branch: None,
            nodes: std::collections::HashMap::new(),
            verdict: None,
            gh: String::from("gh"),
            pr_gh: None,
            pr_checks_polled: None,
            pr_viewed_fetch: None,
            pr_viewed_queue: std::collections::VecDeque::new(),
            pr_viewed_write: None,
            pr_viewed_seq: 0,
            pr_viewed_touched: std::collections::HashMap::new(),
            pr_checkout: None,
            pr_checkout_rx: None,
            tx,
            rx,
        }
    }
}

/// How often an open review tab with running checks re-reads them (#365).
pub(super) const PR_CHECKS_POLL: std::time::Duration = std::time::Duration::from_secs(30);

/// Where GitHub's viewed state for a review tab arrives (#365): the PR's
/// node id and each file's state, or why it could not be read.
pub(super) type PrViewedRx = std::sync::mpsc::Receiver<
    Result<
        (
            String,
            std::collections::BTreeMap<String, crate::pr_review::ViewedState>,
        ),
        String,
    >,
>;

/// Where `gh`'s answer to one viewed mutation arrives (#365).
pub(super) type PrViewedWriteRx = std::sync::mpsc::Receiver<Result<String, String>>;

/// Where a pull request checkout's worktree path and commit, or git's
/// refusal, arrive (#365).
pub(super) type PrCheckoutRx =
    std::sync::mpsc::Receiver<Result<(PathBuf, crate::git::PrWorktree), String>>;

/// What a pull request review tab's `gh` call is fetching (#365).
pub(super) enum PrGhJob {
    /// The PR itself (`gh pr view`), by number or URL.
    View { selector: String },
    /// The whole patch, then the section for `path` opens.
    Diff { path: String },
    /// A failing check's log, for OUTPUT > PR Checks.
    Log { name: String },
    /// The open PRs, for the Review Pull Request picker.
    List,
    /// A background re-read of the PR while its checks run: only the
    /// checks of the open tab for `url` are replaced.
    Checks { url: String },
}

impl App {
    /// Keys while a comment box's reply field has focus: type into the
    /// draft, Enter sends the reply turn, Esc leaves the box (its draft
    /// survives until the box goes), F4 hops to the next box, Shift+F4
    /// ignores this one.
    pub(super) fn handle_comment_focus_key(&mut self, key: KeyEvent) {
        // Cmd+V / Ctrl+V where the terminal hands the chord over as a key
        // rather than a bracketed paste: the reply field is the target.
        if super::key_input::is_clipboard_paste_key(key) {
            if let Some(text) = self.clipboard_text() {
                self.comment_reply_insert(&text);
            }
            return;
        }
        if matches!(key.code, KeyCode::F(4)) {
            if key.modifiers.contains(KeyModifiers::SHIFT) {
                self.ignore_focused_comment();
            } else {
                self.cycle_comment_box();
            }
            return;
        }
        match key.code {
            KeyCode::Esc => {
                self.editor.release_comment_focus();
                return;
            }
            KeyCode::Enter => {
                self.submit_comment_reply();
                return;
            }
            _ => {}
        }
        let Some(focus) = self.editor.comment_focus.as_mut() else {
            return;
        };
        match key.code {
            KeyCode::Backspace if focus.cursor > 0 => {
                let idx = focus
                    .reply
                    .char_indices()
                    .nth(focus.cursor - 1)
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                focus.reply.remove(idx);
                focus.cursor -= 1;
            }
            KeyCode::Delete if focus.cursor < focus.reply.chars().count() => {
                if let Some((idx, _)) = focus.reply.char_indices().nth(focus.cursor) {
                    focus.reply.remove(idx);
                }
            }
            KeyCode::Home => focus.cursor = 0,
            KeyCode::End => focus.cursor = focus.reply.chars().count(),
            KeyCode::Left => focus.cursor = focus.cursor.saturating_sub(1),
            KeyCode::Right => {
                focus.cursor = (focus.cursor + 1).min(focus.reply.chars().count());
            }
            KeyCode::Char(c)
                if !key.modifiers.intersects(
                    KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER,
                ) =>
            {
                let idx = focus
                    .reply
                    .char_indices()
                    .nth(focus.cursor)
                    .map(|(i, _)| i)
                    .unwrap_or(focus.reply.len());
                focus.reply.insert(idx, c);
                focus.cursor += 1;
            }
            _ => {}
        }
    }

    /// Insert pasted text at the reply caret. The field is one line, so line
    /// breaks become spaces and other control characters are dropped.
    pub(super) fn comment_reply_insert(&mut self, text: &str) {
        let Some(focus) = self.editor.comment_focus.as_mut() else {
            return;
        };
        let clean: String = text
            .chars()
            .map(|c| {
                if c == '\n' || c == '\r' || c == '\t' {
                    ' '
                } else {
                    c
                }
            })
            .filter(|c| !c.is_control())
            .collect();
        let idx = focus
            .reply
            .char_indices()
            .nth(focus.cursor)
            .map(|(i, _)| i)
            .unwrap_or(focus.reply.len());
        focus.reply.insert_str(idx, &clean);
        focus.cursor += clean.chars().count();
    }

    /// Enter in the focused box: append the reply to the box (the running
    /// conversation stays visible) and send it to the navigator as a reply
    /// turn carrying the note's context, which may edit when it asks for a
    /// change (#1965).
    pub(super) fn submit_comment_reply(&mut self) {
        let Some(focus) = self.editor.comment_focus.clone() else {
            return;
        };
        let reply = focus.reply.trim().to_string();
        if reply.is_empty() {
            return;
        }
        if self.reply_to_review_thread(focus.id, &reply) {
            return;
        }
        let me = collab_display_name();
        if self.change_note_box(focus.id, |n| {
            n.replies.push(crate::sticky_notes::Reply {
                author: me,
                body: reply.clone(),
            })
        }) {
            self.editor.comment_focus = None;
            self.status = String::from("Reply added to the note");
            return;
        }
        if Self::pending_review_index(focus.id).is_some() {
            self.status =
                String::from("A pending comment has no thread yet; submit the review first");
            return;
        }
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
            self.status = String::from("Reply: no active workspace file");
            return;
        };
        let Some((_, row, note_body)) = self
            .pair
            .navigator_notes
            .get(&file)
            .and_then(|notes| notes.iter().find(|(id, ..)| *id == focus.id))
            .cloned()
        else {
            self.status = String::from("That comment is gone");
            self.editor.comment_focus = None;
            return;
        };
        let content = self.editor.lines.join("\n");
        match host.send_reply_turn(&file, row, &note_body, &reply, &content) {
            Ok(()) => {
                // Only after the send: a failed send keeps the draft for a
                // retry, and appending first would duplicate the reply in
                // the box on every attempt.
                host.append_to_note(focus.id, &format!("you: {reply}"));
                // Show the echo now instead of at the next tick's snapshot,
                // and keep the answer in this same thread.
                self.pair
                    .navigator_notes
                    .insert(file.clone(), host.notes_snapshot(&file));
                self.pair.reply_note = Some(focus.id);
                self.reveal_box = Some(focus.id);
                // The footer says so while the answer is on its way.
                self.reply_waiting = Some(focus.id);
                self.status = format!("Replied to {}", host.name());
                self.begin_navigator_turn(file, row);
                self.editor.comment_focus = None;
            }
            Err(e) => self.status = format!("Reply failed: {e}"),
        }
    }

    /// The workspace-relative key a note on the open file uses.
    pub(super) fn note_file_key(&self) -> Option<String> {
        let path = self.editor.path.as_deref()?;
        repo_relative(&self.tree.root, path)
    }

    /// Notes: Add Note (Cmd+K N) (#367).
    pub(super) fn open_sticky_note_prompt(&mut self) {
        if self.note_file_key().is_none() {
            self.status = String::from("Notes go on files inside the workspace");
            return;
        }
        self.prompt = Some(Prompt {
            label: format!("Note on line {}", self.editor.cursor_row + 1),
            buffer: String::new(),
            caret: usize::MAX,
            anchor: None,
            kind: PromptKind::StickyNote,
            target_dir: self.tree.root.clone(),
            error: None,
        });
    }

    pub(super) fn add_sticky_note(&mut self, body: &str) {
        let Some(file) = self.note_file_key() else {
            return;
        };
        if body.is_empty() {
            return;
        }
        let row = self.editor.cursor_row;
        let anchor = self.editor.lines.get(row).cloned().unwrap_or_default();
        let note = self
            .notes
            .add(&collab_display_name(), &file, row, &anchor, body);
        self.publish_note(&note);
        self.status = String::from("Note added");
    }

    /// Send a changed note to the session and keep the store current.
    pub(super) fn publish_note(&mut self, note: &crate::sticky_notes::Note) {
        let mut session = self.collab.session.take();
        if let Some(s) = session.as_mut() {
            s.send_note(note);
        }
        self.save_notes(session.as_ref());
        self.collab.session = session;
    }

    /// The owner (or a lone croft) writes the notes; a guest's copy lives
    /// with the owner.
    pub(super) fn save_notes(&mut self, session: Option<&crate::collab::CollabSession>) {
        if session.is_some_and(|s| s.role == crate::collab::CollabRole::Guest) {
            return;
        }
        if let Some(path) = &self.notes_path {
            let _ = self.notes.save(path);
        }
    }

    /// A note's comment-box id: high in the id space, clear of navigator
    /// notes (from 1), GitHub ids (~4e9) and pending review comments (top).
    pub(super) fn note_box_id(id: &str) -> u64 {
        let mut h: u64 = 0xcbf29ce484222325;
        for b in id.bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x100000001b3);
        }
        (1 << 62) | (h & ((1 << 61) - 1))
    }

    /// Change the note behind box `id`, if it is one. Returns whether it was.
    pub(super) fn change_note_box(
        &mut self,
        id: u64,
        change: impl FnOnce(&mut crate::sticky_notes::Note),
    ) -> bool {
        let Some(note_id) = self.note_box_ids.get(&id).cloned() else {
            return false;
        };
        if let Some(note) = self.notes.update(&note_id, change) {
            self.publish_note(&note);
        }
        true
    }

    /// Notes: Delete Note: the focused note, else the one on the caret's
    /// line. A note further down is never reached for: a tombstone can't be
    /// undone, so the command deletes only a note the user is on (#1131).
    pub(super) fn delete_sticky_note_here(&mut self) {
        let id = self
            .editor
            .comment_focus
            .as_ref()
            .map(|f| f.id)
            .filter(|id| self.note_box_ids.contains_key(id))
            .or_else(|| {
                let file = self.note_file_key()?;
                let lines = &self.editor.lines;
                self.notes
                    .on_file(&file)
                    .find(|n| n.place(lines) == self.editor.cursor_row)
                    .map(|n| Self::note_box_id(&n.id))
            });
        let Some(note) = id
            .and_then(|id| self.note_box_ids.get(&id))
            .and_then(|note_id| self.notes.get(note_id))
        else {
            self.status = String::from("No note on this line");
            return;
        };
        let line = note.place(&self.editor.lines) + 1;
        let first = note.body.lines().next().unwrap_or_default();
        // The first words, cut at a space so the status doesn't end mid-word.
        let mut gist = truncate_for_display(first, 40);
        if gist.len() < first.len()
            && let Some(cut) = gist.rfind(' ')
        {
            gist.truncate(cut);
        }
        if id.is_some_and(|id| self.change_note_box(id, |n| n.deleted = true)) {
            self.status = format!("Note deleted on line {line}: {gist}");
        }
    }

    /// Box ids for pending comments count down from the top of the id
    /// space, clear of navigator notes (from 1) and GitHub ids (~4e9).
    pub(super) const PENDING_REVIEW_ID: u64 = u64::MAX - 1_000_000;

    /// The pending comment a box id names, as an index.
    pub(super) fn pending_review_index(id: u64) -> Option<usize> {
        id.checked_sub(Self::PENDING_REVIEW_ID).map(|i| i as usize)
    }

    /// Review: Add Comment on This Line (#366).
    pub(super) fn open_review_comment_prompt(&mut self) {
        let Some((_, _, rel, _)) = self.review_context() else {
            return;
        };
        self.prompt = Some(Prompt {
            label: format!("Comment on {rel}:{}", self.editor.cursor_row + 1),
            buffer: String::new(),
            caret: usize::MAX,
            anchor: None,
            kind: PromptKind::ReviewComment,
            // Carries the repo-relative path, so the comment lands on the
            // file it was asked about.
            target_dir: PathBuf::from(rel),
            error: None,
        });
    }

    pub(super) fn add_pending_review_comment(&mut self, body: &str, rel: PathBuf) {
        if body.is_empty() {
            return;
        }
        let Some((root, number)) = self.review.pr.clone() else {
            return;
        };
        if !self.pending_is_for(&root, &number) {
            return;
        }
        self.review.pending_pr = Some((root, number));
        self.review
            .pending
            .push(crate::review_threads::PendingComment {
                path: rel.to_string_lossy().into_owned(),
                line: self.editor.cursor_row,
                body: body.to_string(),
            });
        self.status = format!(
            "{} pending comment(s): Review: Submit Review sends them",
            self.review.pending.len()
        );
    }

    /// Whether the pending comments (if any) were written on PR `number` in
    /// `root`. Comments written on another PR (another branch, another
    /// repository of the workspace) must never post here; the status says
    /// which PR they belong to.
    pub(super) fn pending_is_for(&mut self, root: &Path, number: &str) -> bool {
        match &self.review.pending_pr {
            Some((r, n)) if !self.review.pending.is_empty() && (r != root || n != number) => {
                self.status = format!(
                    "{} pending comment(s) belong to PR #{n} in {}: submit or discard them there first",
                    self.review.pending.len(),
                    r.display()
                );
                false
            }
            _ => true,
        }
    }

    /// Review: Submit Review: pick the verdict, then type the summary.
    pub(super) fn open_review_submit(&mut self) {
        if self.review_context().is_none() {
            return;
        }
        let rows = [
            ("COMMENT", "Comment"),
            ("APPROVE", "Approve"),
            ("REQUEST_CHANGES", "Request Changes"),
        ]
        .into_iter()
        .map(|(id, label)| crate::widgets::list_picker::ListRow {
            id: id.to_string(),
            label: format!("{label} ({} pending comment(s))", self.review.pending.len()),
        })
        .collect();
        self.open_list_picker(
            crate::widgets::list_picker::ListPicker::new(
                crate::widgets::list_picker::ListPurpose::ReviewVerdict,
                "Submit Review",
                rows,
            ),
            "",
        );
    }

    pub(super) fn submit_review(&mut self, summary: String) {
        use crate::review_threads::ReviewEvent;
        let event = self.review.verdict.take().unwrap_or(ReviewEvent::Comment);
        let Some((root, number)) = self.review.pr.clone() else {
            return;
        };
        if !self.pending_is_for(&root, &number) {
            return;
        }
        if self.review.submit.is_some() {
            self.status = String::from("A review is already being submitted");
            return;
        }
        if event == ReviewEvent::Comment && summary.is_empty() && self.review.pending.is_empty() {
            self.status = String::from("Nothing to submit: add a comment or a summary");
            return;
        }
        let job = crate::review_ops::Job::Submit {
            number,
            event,
            summary,
            pending: self.review.pending.clone(),
            settles: crate::review_ops::Settles {
                pending: self.review.pending.clone(),
                ..Default::default()
            },
        };
        self.start_review_submit(root, job, "Submitting review…");
    }

    /// Post a review as the `review-submit` job, saying `status` while it
    /// runs. Its answer comes back through [`Self::drain_review_ops`].
    fn start_review_submit(&mut self, root: PathBuf, job: crate::review_ops::Job, status: &str) {
        let program = self.review.gh.clone();
        let submit = crate::jobs::Job::spawn("review-submit", crate::jobs::Start::Now, move || {
            crate::review_ops::run(&program, &root, job, crate::pr_review::GH_TIMEOUT)
        });
        match submit {
            Ok(submit) => {
                self.review.submit = Some(submit);
                self.status = String::from(status);
            }
            Err(e) => self.status = format!("Could not submit the review: {e}"),
        }
    }

    /// Review: Resolve or Unresolve Thread: the focused box, else the next
    /// one from the caret.
    pub(super) fn toggle_review_thread_resolved(&mut self) {
        let id = self
            .editor
            .comment_focus
            .as_ref()
            .map(|f| f.id)
            .or_else(|| self.next_comment_from_caret().map(|(id, _)| id));
        let Some(thread) = id.and_then(|id| {
            self.review
                .boxes
                .as_ref()
                .and_then(|(_, ts)| ts.iter().find(|t| t.id == id).cloned())
        }) else {
            self.status = String::from("No review thread here");
            return;
        };
        let (Some(node), Some((root, _))) = (
            self.review.nodes.get(&thread.id).cloned(),
            self.review.pr.clone(),
        ) else {
            self.status =
                String::from("GitHub didn't report this thread's id; reload the comments");
            return;
        };
        crate::review_ops::spawn(
            self.review.gh.clone(),
            root,
            crate::review_ops::Job::Resolve {
                thread: thread.id,
                node,
                resolve: !thread.resolved,
            },
            self.review.tx.clone(),
        );
    }

    /// A reply typed into a review thread's box goes to GitHub. Returns
    /// false when the focused box is not a review thread.
    pub(super) fn reply_to_review_thread(&mut self, id: u64, text: &str) -> bool {
        let is_thread = self
            .review
            .boxes
            .as_ref()
            .is_some_and(|(_, ts)| ts.iter().any(|t| t.id == id));
        if !is_thread {
            return false;
        }
        let Some((root, number)) = self.review.pr.clone() else {
            return false;
        };
        crate::review_ops::spawn(
            self.review.gh.clone(),
            root,
            crate::review_ops::Job::Reply {
                number,
                thread: id,
                text: text.to_string(),
            },
            self.review.tx.clone(),
        );
        self.editor.comment_focus = None;
        self.status = String::from("Replying…");
        true
    }

    /// Apply finished review jobs.
    pub fn drain_review_ops(&mut self) -> bool {
        use crate::review_ops::Outcome;
        let mut changed = false;
        let mut outcomes: Vec<Outcome> =
            std::iter::from_fn(|| self.review.rx.try_recv().ok()).collect();
        match self.review.submit.as_ref().map(crate::jobs::Job::poll) {
            None | Some(crate::jobs::Poll::Pending) => {}
            Some(crate::jobs::Poll::Done(out)) => {
                self.review.submit = None;
                outcomes.push(out);
            }
            // Its thread crashed, and the crash notice said so. The comments
            // it was posting are still pending, and the next submit goes
            // ahead instead of being refused as already running (#2578).
            Some(crate::jobs::Poll::Died) => {
                self.review.submit = None;
                changed = true;
            }
        }
        for out in outcomes {
            changed = true;
            match out {
                Outcome::Replied { thread, text } => {
                    if let Some((_, ts)) = &mut self.review.boxes
                        && let Some(t) = ts.iter_mut().find(|t| t.id == thread)
                    {
                        t.body.push_str(&format!("\n\nyou: {text}"));
                    }
                    self.status = String::from("Reply posted");
                }
                Outcome::Resolved { thread, resolved } => {
                    if let Some((_, ts)) = &mut self.review.boxes
                        && let Some(t) = ts.iter_mut().find(|t| t.id == thread)
                    {
                        t.resolved = resolved;
                    }
                    self.status = String::from(if resolved {
                        "Thread resolved"
                    } else {
                        "Thread reopened"
                    });
                }
                Outcome::Submitted {
                    inline,
                    folded,
                    settles,
                } => {
                    self.review.pending.retain(|c| !settles.pending.contains(c));
                    if self.review.pending.is_empty() {
                        self.review.pending_pr = None;
                    }
                    // Exported navigator notes now live on GitHub; reload
                    // shows them there, as threads, rather than twice.
                    // Exported sticky notes are settled: resolved for everyone.
                    for id in settles.sticky {
                        if let Some(n) = self.notes.update(&id, |n| n.resolved = true) {
                            self.publish_note(&n);
                        }
                    }
                    let exported = settles.notes;
                    if !exported.is_empty() {
                        for id in &exported {
                            if let Some(host) = &self.pair.host {
                                host.remove_note(*id);
                            }
                        }
                        for list in self.pair.navigator_notes.values_mut() {
                            list.retain(|(id, ..)| !exported.contains(id));
                        }
                        if self.editor.path.is_some() {
                            self.load_review_threads();
                        }
                    }
                    self.status = match folded {
                        0 => format!("Review submitted with {inline} comment(s)"),
                        n => format!(
                            "Review submitted: {inline} inline, {n} outside the diff moved into the summary"
                        ),
                    };
                }
                Outcome::Threads {
                    root,
                    number,
                    path,
                    rel,
                    threads,
                    states,
                } => self.show_review_threads(root, number, path, rel, threads, states),
                Outcome::ExportReady {
                    root,
                    number,
                    comments,
                    notes,
                    inline,
                } => self.show_export_ready(root, number, comments, notes, inline),
                Outcome::NoPr => {
                    self.status = String::from("No PR for this branch — check it out first");
                }
                Outcome::SubmitFailed(e) => self.status = e,
                // A failed reply or load leaves a submission in flight alone.
                Outcome::Failed(e) => self.status = e,
            }
        }
        changed
    }

    /// Follow the open file to its new path so its review boxes survive a
    /// rename or an explorer cut/paste (#366).
    ///
    /// Both guards — the render merge and the F4 walk — compare the stored
    /// path against `editor.path`. A rename repoints the tab and would
    /// otherwise leave the field naming a path nothing matches, so the boxes
    /// vanish from the buffer the user is still editing and the field holds
    /// unreachable garbage.
    pub(super) fn rename_review_boxes_path(&mut self, old: &Path, new: &Path) {
        if let Some((p, _)) = &mut self.review.boxes
            && p == old
        {
            *p = new.to_path_buf();
        }
    }

    /// Dismiss one comment box: drop the note from the pilot's state and
    /// from the local snapshot (the next poll would resurrect it otherwise
    /// only if the pilot still had it).
    pub(super) fn ignore_comment_box(&mut self, id: u64) {
        self.editor.reply_drafts.remove(&id);
        // A note's ✕ resolves it (and a resolved note's reopens it): notes
        // are shared, so dismissing one is a decision for everyone.
        if self.change_note_box(id, |n| n.resolved = !n.resolved) {
            self.status = String::from("Note resolved or reopened");
            return;
        }
        if let Some(host) = &self.pair.host {
            host.remove_note(id);
        }
        for notes in self.pair.navigator_notes.values_mut() {
            notes.retain(|(nid, ..)| *nid != id);
        }
        // Review boxes share this footer and this hit-test, so without
        // retaining here the button would report "Comment ignored" and the
        // box would return on the very next frame (#366).
        //
        // Matching on the id alone is safe because the two sources cannot
        // collide in practice: a navigator note's id counts up from 1 (see
        // `pair.rs`'s `take_note_id`, over `next_note_id`), while a review
        // thread's is GitHub's own comment id, currently around 3.9e9. If
        // notes ever gain a wider allocator, this needs a tag rather than a
        // bare id.
        if let Some((_, threads)) = &mut self.review.boxes {
            threads.retain(|t| t.id != id);
        }
        if let Some(i) = Self::pending_review_index(id)
            && i < self.review.pending.len()
        {
            self.review.pending.remove(i);
        }
        if self
            .editor
            .comment_focus
            .as_ref()
            .is_some_and(|f| f.id == id)
        {
            self.editor.comment_focus = None;
        }
        self.status = String::from("Comment ignored");
    }

    /// Shift+F4 / palette: ignore the focused box, or the next one from the
    /// caret when none is focused.
    pub(super) fn ignore_focused_comment(&mut self) {
        let id = self
            .editor
            .comment_focus
            .as_ref()
            .map(|f| f.id)
            .or_else(|| self.next_comment_from_caret().map(|(id, _)| id));
        match id {
            Some(id) => self.ignore_comment_box(id),
            None => self.status = String::from("No navigator comments in this file"),
        }
    }

    /// The active file's next comment from the caret (by row, wrapping):
    /// (id, row).
    pub(super) fn next_comment_from_caret(&self) -> Option<(u64, usize)> {
        // Built from the same two SOURCES the render merges, in the same
        // order, rather than from `editor.comment_boxes` itself: that field
        // is a render output, so reading it would make F4 depend on a frame
        // having been drawn first, and the walk would find nothing before
        // the first render. Review threads are included so F4 reaches them
        // too (#366) — reading only the navigator's notes left review boxes
        // on screen but unreachable by keyboard, reported as "No navigator
        // comments in this file" while the user was looking at several.
        let mut notes: Vec<(u64, usize, String)> = self
            .editor
            .path
            .as_ref()
            .and_then(|p| collab_file_key(&self.tree.root, p))
            .and_then(|file| self.pair.navigator_notes.get(&file))
            .cloned()
            .unwrap_or_default();
        if let Some((path, threads)) = &self.review.boxes
            && self.editor.path.as_deref() == Some(path.as_path())
        {
            let lines = self.editor.lines.len();
            notes.extend(
                threads
                    .iter()
                    .map(|t| (t.id, t.box_line(lines), t.body.clone())),
            );
        }
        // Unresolved sticky notes (#367) too: F4 is how they are walked.
        if let Some(file) = self.note_file_key() {
            let lines = &self.editor.lines;
            notes.extend(
                self.notes
                    .on_file(&file)
                    .filter(|n| !n.resolved)
                    .map(|n| (Self::note_box_id(&n.id), n.place(lines), n.body.clone())),
            );
            notes.sort_by_key(|(_, row, _)| *row);
        }
        if notes.is_empty() {
            return None;
        }
        let here = self
            .editor
            .comment_focus
            .as_ref()
            .and_then(|f| notes.iter().position(|(id, ..)| *id == f.id))
            .map(|i| (notes[i].1, i))
            .unwrap_or((self.editor.cursor_row, usize::MAX));
        let idx = next_note_by_row(&notes, here);
        Some((notes[idx].0, notes[idx].1))
    }

    /// F4: focus the active file's next comment box (by row, wrapping),
    /// jumping the caret to its anchor line so the box scrolls into view.
    pub(super) fn cycle_comment_box(&mut self) {
        let Some((id, row)) = self.next_comment_from_caret() else {
            self.status = String::from("No navigator comments in this file");
            return;
        };
        let row = row.min(self.editor.lines.len().saturating_sub(1));
        let path = self.editor.path.clone().expect("comments imply a file");
        match self.open_at(&path, row, 0) {
            Ok(()) => {
                self.editor.release_comment_focus();
                self.editor.comment_focus = Some(self.editor.focus_for_comment(id));
            }
            Err(e) => self.status = format!("Comment jump failed: {e}"),
        }
    }

    /// The open file's review context (#366): (repo root the `gh` calls run
    /// in, the file, its repo-relative path, the branch's PR number), or
    /// `None` with the reason in the status bar.
    pub(super) fn review_context(&mut self) -> Option<(PathBuf, PathBuf, String, String)> {
        let (root, path, rel) = self.review_file_context()?;
        let number = self.review_pr_number(&root)?;
        Some((root, path, rel, number))
    }

    /// [`Self::review_context`] without the PR number, which costs a `gh`
    /// call: the root, the file and its repo-relative path.
    pub(super) fn review_file_context(&mut self) -> Option<(PathBuf, PathBuf, String)> {
        let Some(path) = self.editor.path.clone() else {
            self.status = String::from("Open a file from the PR first");
            return None;
        };
        // The root that OWNS the open file, not the primary. In a
        // multi-root workspace the two differ, and using the primary runs
        // `gh` in the wrong repository — which answers about a different
        // PR entirely rather than failing.
        let root = self.active_workspace_root();
        // Relative to the REPOSITORY TOPLEVEL, not the workspace root. The
        // API's `path` is repo-relative, and the two coincide only when the
        // workspace root IS the toplevel — open croft on `repo/src` and
        // every comparison fails silently, so a file with review comments
        // reports having none. That is #139's rule; this is the same trap in
        // a new place.
        let Some(repo_root) = self.git_worker_for_root(&root).status().repo_root.clone() else {
            self.status = String::from("This folder is not inside a git repository");
            return None;
        };
        let Ok(rel) = path.strip_prefix(&repo_root) else {
            self.status = format!(
                "{} is outside the repository, so it has no review comments",
                path.display()
            );
            return None;
        };
        // Forward slashes: the API always uses them, and on Windows a
        // `to_string_lossy` here yields backslashes that match nothing.
        let rel = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect::<Vec<_>>()
            .join("/");
        Some((root, path, rel))
    }

    /// Remember the PR under review, with the branch it belongs to.
    pub(super) fn set_review_pr(&mut self, root: PathBuf, number: String) {
        self.review.pr_branch = self.git_worker_for_root(&root).status().branch.clone();
        self.review.pr = Some((root, number));
    }

    /// The PR number for `root`'s branch, remembered for the write side, or
    /// `None` with the reason in the status bar.
    pub(super) fn review_pr_number(&mut self, root: &Path) -> Option<String> {
        // The PR already loaded for this root, when there is one: this runs
        // on the UI thread for every comment and submit, and asking GitHub
        // each time froze croft on a slow network or a gh auth prompt.
        let branch = self.git_worker_for_root(root).status().branch.clone();
        if let Some((r, number)) = &self.review.pr
            && r == root
            && branch.is_some()
            && branch == self.review.pr_branch
        {
            return Some(number.clone());
        }
        let out = crate::gh::Client::new(&self.review.gh, root, std::time::Duration::from_secs(5))
            .run(&["pr", "view", "--json", "number", "--jq", ".number"]);
        // Only a number is a PR to comment on: any other answer, however
        // gh came to give it, is none.
        let answer = out.and_then(|stdout| {
            std::str::from_utf8(&stdout)
                .ok()
                .and_then(|text| text.trim().parse::<u64>().ok())
                .map(|n| n.to_string())
                .ok_or_else(|| crate::gh::Error::NoAnswer(String::from("not a PR number")))
        });
        let number = match answer {
            Ok(number) => number,
            // A gh that is missing or signed out says how to fix it, as the
            // review tab does (#917), not that the branch has no PR.
            Err(e) => {
                let why = match e {
                    crate::gh::Error::Start(why) => Some(why),
                    crate::gh::Error::SignedOut => Some(String::from(crate::gh::SIGNED_OUT)),
                    crate::gh::Error::NoAnswer(_) | crate::gh::Error::Refused { .. } => None,
                };
                self.status = match why {
                    Some(why) => format!("Could not find this branch's PR: {why}"),
                    None => String::from("No PR for this branch — check it out first"),
                };
                return None;
            }
        };
        self.set_review_pr(root.to_path_buf(), number.clone());
        Some(number)
    }

    /// Source Control: Export Comments to Pull Request (#368): the
    /// navigator's notes (marked as AI-authored) and your pending comments,
    /// previewed as a list before anything is posted.
    pub(super) fn open_export_comments(&mut self) {
        let root = self.active_workspace_root();
        let Some(repo_root) = self.git_worker_for_root(&root).status().repo_root.clone() else {
            self.status = String::from("This folder is not inside a git repository");
            return;
        };
        let prefix = self.review.ai_prefix.clone();
        let mut comments = self.review.pending.clone();
        let mut notes = Vec::new();
        for (file, list) in &self.pair.navigator_notes {
            let Some(rel) = repo_relative(&repo_root, &self.tree.root.join(file)) else {
                continue;
            };
            for (id, row, body) in list {
                comments.push(crate::review_threads::PendingComment {
                    path: rel.clone(),
                    line: *row,
                    body: format!("{prefix}{body}"),
                });
                notes.push(*id);
            }
        }
        // Unresolved sticky notes (#367), each with its author and replies.
        let mut exported_notes = Vec::new();
        for n in self.notes.live().filter(|n| !n.resolved) {
            let Some(rel) = repo_relative(&repo_root, &self.tree.root.join(&n.file)) else {
                continue;
            };
            let lines = std::fs::read_to_string(self.tree.root.join(&n.file))
                .map(|t| t.lines().map(str::to_string).collect::<Vec<_>>())
                .unwrap_or_default();
            comments.push(crate::review_threads::PendingComment {
                path: rel,
                line: n.place(&lines),
                body: format!("{}: {}", n.author, n.text()),
            });
            exported_notes.push(n.id.clone());
        }
        self.review.export_sticky = exported_notes;
        if comments.is_empty() {
            self.status = String::from("No comments to export");
            return;
        }
        comments.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
        // Finding the PR and reading its diff are `gh` calls, which can take
        // as long as the network does: off the frame loop, the preview
        // opens when they answer.
        crate::review_ops::spawn(
            self.review.gh.clone(),
            root,
            crate::review_ops::Job::ExportPreview { comments, notes },
            self.review.tx.clone(),
        );
        self.status = String::from("Preparing the export\u{2026}");
    }

    /// Open the export preview once its PR and diff are known.
    pub(super) fn show_export_ready(
        &mut self,
        root: PathBuf,
        number: String,
        comments: Vec<crate::review_threads::PendingComment>,
        notes: Vec<u64>,
        inline: usize,
    ) {
        self.set_review_pr(root.clone(), number.clone());
        self.review.export_pr = Some((root, number.clone()));
        let mut rows = vec![crate::widgets::list_picker::ListRow {
            id: String::from("post"),
            label: format!(
                "Post to PR #{number}: {inline} inline, {} in the summary",
                comments.len() - inline
            ),
        }];
        rows.extend(comments.iter().enumerate().map(|(i, c)| {
            crate::widgets::list_picker::ListRow {
                id: format!("c{i}"),
                label: format!(
                    "  {}:{}  {}",
                    c.path,
                    c.line + 1,
                    c.body.lines().next().unwrap_or_default()
                ),
            }
        }));
        self.review.export = Some((comments, notes, rows));
        self.show_export_preview();
    }

    pub(super) fn show_export_preview(&mut self) {
        let Some((_, _, rows)) = &self.review.export else {
            return;
        };
        let rows = rows.clone();
        self.open_list_picker(
            crate::widgets::list_picker::ListPicker::new(
                crate::widgets::list_picker::ListPurpose::ExportComments,
                "Export Comments to Pull Request",
                rows,
            ),
            "",
        );
    }

    /// Post the previewed export as a Comment review.
    pub(super) fn post_exported_comments(&mut self) {
        let Some((comments, notes, _)) = self.review.export.take() else {
            return;
        };
        let Some((root, number)) = self.review.export_pr.take() else {
            return;
        };
        let sticky = std::mem::take(&mut self.review.export_sticky);
        if !self.pending_is_for(&root, &number) {
            return;
        }
        if self.review.submit.is_some() {
            self.status = String::from("A review is already being submitted");
            return;
        }
        let pending: Vec<_> = self
            .review
            .pending
            .iter()
            .filter(|c| comments.contains(c))
            .cloned()
            .collect();
        let job = crate::review_ops::Job::Submit {
            number,
            event: crate::review_threads::ReviewEvent::Comment,
            summary: String::new(),
            pending: comments,
            settles: crate::review_ops::Settles {
                notes,
                sticky,
                pending,
            },
        };
        self.start_review_submit(root, job, "Posting comments…");
    }

    /// Load this PR's review threads onto the open file as comment boxes
    /// (#366).
    ///
    /// Only threads for THIS file. A review's comments span the whole PR,
    /// and hanging another file's objections off this buffer's line numbers
    /// would put them against unrelated code — the same failure as placing
    /// an outdated thread silently, arriving through the other axis.
    pub(super) fn load_review_threads(&mut self) {
        let Some((root, path, rel)) = self.review_file_context() else {
            return;
        };
        // `gh` over the network, several calls for a big PR: off the frame
        // loop. The threads come back keyed to `path`, the file asked about.
        crate::review_ops::spawn(
            self.review.gh.clone(),
            root,
            crate::review_ops::Job::LoadThreads { path, rel },
            self.review.tx.clone(),
        );
        self.status = String::from("Loading review comments\u{2026}");
    }

    /// Show threads read by [`Self::load_review_threads`].
    pub(super) fn show_review_threads(
        &mut self,
        root: PathBuf,
        number: String,
        path: PathBuf,
        rel: String,
        mut threads: Vec<crate::review_threads::Thread>,
        states: std::collections::HashMap<u64, (String, bool)>,
    ) {
        self.set_review_pr(root, number);
        for t in &mut threads {
            if let Some((node, resolved)) = states.get(&t.id) {
                t.resolved = *resolved;
                self.review.nodes.insert(t.id, node.clone());
            }
        }
        if threads.is_empty() {
            self.status = format!("No review comments on {rel}");
            return;
        }
        let outdated = threads
            .iter()
            .filter(|t| matches!(t.anchor, crate::review_threads::Anchor::Outdated(_)))
            .count();
        // Stored against the file they describe; the render derives each
        // box's row and title from the buffer as it is at that moment.
        // `path` is the file the `gh` query was about, carried through the
        // worker, not whatever `editor.path` says now: the user may have
        // switched tabs while it ran.
        self.review.boxes = Some((path, threads.clone()));
        self.status = match outdated {
            0 => format!("{} review comments on {rel}", threads.len()),
            n => format!(
                "{} review comments on {rel} \u{b7} {n} outdated, shown where they WERE",
                threads.len()
            ),
        };
    }

    pub(super) fn pr_viewed_path() -> PathBuf {
        croft_cache_dir().join("pr-viewed.json")
    }

    /// Open pull request `pr` for review in its own tab (#365), with the
    /// viewed marks remembered for `key` (`owner/repo#n`).
    pub fn open_pr_review(&mut self, pr: crate::pr_review::PrInfo, key: String) {
        let store = crate::pr_review::ViewedStore::load(&Self::pr_viewed_path());
        let viewed = store.viewed(&key);
        let n = pr.number;
        self.editor
            .open_pr_review(crate::widgets::pr_review::PrReviewView::new(
                pr, key, viewed,
            ));
        self.focus_pane(Pane::Editor);
        self.status = format!("Reviewing PR #{n}");
    }

    /// Ask for a pull request by number or URL (#365).
    pub(super) fn open_pr_number_prompt(&mut self) {
        use crate::widgets::input_prompt::{InputPrompt, InputPurpose};
        self.open_input_prompt(InputPrompt::new(
            InputPurpose::PullRequestNumber,
            String::from("Review Pull Request"),
            String::from("number, #number, or the PR's URL"),
        ));
    }

    /// The Review Pull Request prompt's answer.
    pub(super) fn submit_pr_number(&mut self, input: &str) {
        match crate::pr_review::parse_pr_selector(input) {
            Some(selector) => self.start_pr_review(selector),
            None => {
                self.status = format!("{:?} is not a pull request number", input.trim());
            }
        }
    }

    /// Fetch the pull request `selector` names (a number, or its URL) with
    /// `gh` and open it for review once it arrives.
    pub(super) fn start_pr_review(&mut self, selector: String) {
        self.status = format!("Loading PR {selector}…");
        let args = crate::pr_review::view_args(&selector);
        self.spawn_pr_gh(PrGhJob::View { selector }, args);
    }

    /// Run one `gh` call for the review tab on a worker (#365): a slow
    /// network or a large log never stalls input or redraws, and the call
    /// is killed at [`crate::pr_review::GH_TIMEOUT`]. A newer call replaces
    /// one still running, whose answer is then dropped.
    pub(super) fn spawn_pr_gh(&mut self, job: PrGhJob, args: Vec<String>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let gh = self.review.gh.clone();
        let root = self.workspace_root().to_path_buf();
        std::thread::spawn(move || {
            let _ = tx.send(crate::pr_review::run_gh(
                &gh,
                &args,
                &root,
                crate::pr_review::GH_TIMEOUT,
            ));
        });
        self.review.pr_gh = Some((job, rx));
    }

    /// Read GitHub's viewed state for the open review tab on a worker
    /// (#365). A PR whose key names no GitHub repository reads nothing, and
    /// its marks stay local.
    pub(super) fn start_pr_viewed_fetch(&mut self) {
        let Some(view) = self.editor.pr_review.as_ref() else {
            return;
        };
        let key = view.key.clone();
        let number = view.pr.number;
        let slug = key.split('#').next().unwrap_or_default().to_string();
        if crate::pr_review::viewed_query_args(&slug, number, None).is_none() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let gh = self.review.gh.clone();
        let root = self.workspace_root().to_path_buf();
        std::thread::spawn(move || {
            let _ = tx.send(crate::pr_review::fetch_viewed(
                &gh,
                &slug,
                number,
                &root,
                crate::pr_review::GH_TIMEOUT,
            ));
        });
        self.review.pr_viewed_fetch = Some((key, self.review.pr_viewed_seq, rx));
    }

    /// Queue a viewed mark for GitHub (#365), stamping its file so a
    /// viewed-state read already under way cannot undo it.
    pub(super) fn queue_pr_viewed_write(&mut self, write: PrViewedWrite) {
        self.touch_pr_viewed(&write.key, &write.path);
        self.review.pr_viewed_queue.push_back(write);
    }

    /// Stamp `(key, path)` with the next [`Self::pr_viewed_seq`].
    pub(super) fn touch_pr_viewed(&mut self, key: &str, path: &str) {
        self.review.pr_viewed_seq += 1;
        self.review.pr_viewed_touched.insert(
            (key.to_string(), path.to_string()),
            self.review.pr_viewed_seq,
        );
    }

    /// Whether GitHub's answer from a read that began at `since` may be
    /// older than a viewed write of `path` in the tab keyed `key`: one
    /// still queued or in flight, or one that settled after the read began.
    pub(super) fn pr_viewed_fenced(&self, key: &str, path: &str, since: u64) -> bool {
        let pending = self
            .review
            .pr_viewed_queue
            .iter()
            .any(|w| w.key == key && w.path == path)
            || self
                .review
                .pr_viewed_write
                .as_ref()
                .is_some_and(|(k, p, _)| k == key && p == path);
        pending
            || self
                .review
                .pr_viewed_touched
                .get(&(key.to_string(), path.to_string()))
                .is_some_and(|&stamp| stamp > since)
    }

    /// Apply GitHub's viewed state when it arrives, report a failed viewed
    /// mutation once per tab, and send the next queued one (#365). Returns
    /// true when it changed what is on screen.
    pub(super) fn poll_pr_viewed(&mut self) -> bool {
        use std::sync::mpsc::TryRecvError;
        let mut changed = false;
        if let Some((key, since, rx)) = self.review.pr_viewed_fetch.as_ref() {
            let got = rx.try_recv();
            if !matches!(got, Err(TryRecvError::Empty)) {
                let (key, since) = (key.clone(), *since);
                self.review.pr_viewed_fetch = None;
                // gh missing, signed out or refused: the marks stay local,
                // exactly as before, and nothing is said about it.
                if let Ok(Ok((pr_id, states))) = got {
                    changed |= self.apply_github_viewed(&key, since, pr_id, states);
                }
            }
        }
        if let Some((key, path, rx)) = self.review.pr_viewed_write.as_ref() {
            let got = rx.try_recv();
            if !matches!(got, Err(TryRecvError::Empty)) {
                let (key, path) = (key.clone(), path.clone());
                self.review.pr_viewed_write = None;
                // Settled after any read already under way began: that
                // read may predate it.
                self.touch_pr_viewed(&key, &path);
                let why = match got {
                    Ok(Ok(_)) => None,
                    Ok(Err(why)) => Some(why),
                    Err(_) => Some(String::from("gh stopped without answering")),
                };
                if let Some(why) = why {
                    let warned = self
                        .editor
                        .pr_review
                        .as_mut()
                        .filter(|v| v.key == key)
                        .is_some_and(|v| std::mem::replace(&mut v.sync_warned, true));
                    if !warned {
                        self.status = format!(
                            "Viewed state saved locally; GitHub could not be updated: {why}"
                        );
                        changed = true;
                    }
                }
            }
        }
        if self.review.pr_viewed_write.is_none()
            && let Some(write) = self.review.pr_viewed_queue.pop_front()
        {
            let args = crate::pr_review::mark_viewed_args(&write.pr_id, &write.path, write.viewed);
            let (tx, rx) = std::sync::mpsc::channel();
            let gh = self.review.gh.clone();
            let root = self.workspace_root().to_path_buf();
            std::thread::spawn(move || {
                let _ = tx.send(crate::pr_review::run_gh(
                    &gh,
                    &args,
                    &root,
                    crate::pr_review::GH_TIMEOUT,
                ));
            });
            self.review.pr_viewed_write = Some((write.key, write.path, rx));
        }
        changed
    }

    /// GitHub's viewed state for the tab keyed `key`, read from `since`,
    /// becomes the truth (#365): the checkboxes and the local store follow
    /// it, except for a file toggled while the answer was on its way, whose
    /// newer mark is sent to GitHub instead, and a file whose write had not
    /// settled when the read began, which keeps its mark. Files GitHub did
    /// not list keep their local mark.
    pub(super) fn apply_github_viewed(
        &mut self,
        key: &str,
        since: u64,
        pr_id: String,
        states: std::collections::BTreeMap<String, crate::pr_review::ViewedState>,
    ) -> bool {
        if self.editor.pr_review.as_ref().is_none_or(|v| v.key != key) {
            return false;
        }
        let states: Vec<_> = states
            .into_iter()
            .filter(|(path, _)| !self.pr_viewed_fenced(key, path, since))
            .collect();
        let Some(view) = self.editor.pr_review.as_mut() else {
            return false;
        };
        let store_path = Self::pr_viewed_path();
        let mut store = crate::pr_review::ViewedStore::load(&store_path);
        let unsynced = std::mem::take(&mut view.unsynced);
        let mut resend = Vec::new();
        for (path, state) in states {
            let local = view.viewed.contains(&path);
            if unsynced.contains(&path) {
                if local != state.is_viewed() {
                    resend.push(PrViewedWrite {
                        key: key.to_string(),
                        pr_id: pr_id.clone(),
                        path,
                        viewed: local,
                    });
                }
                continue;
            }
            store.set(key, &path, state.is_viewed());
            if state.is_viewed() {
                view.viewed.insert(path);
            } else {
                view.viewed.remove(&path);
            }
        }
        view.github_id = Some(pr_id);
        // GitHub holds the marks now; a cache that cannot be written only
        // costs the offline copy.
        let _ = store.save(&store_path);
        for write in resend {
            self.queue_pr_viewed_write(write);
        }
        true
    }

    /// While the open review tab has checks still running, re-read the PR
    /// every [`PR_CHECKS_POLL`] so they turn green or red on their own
    /// (#365). Never while another review call is in flight, which it would
    /// otherwise replace.
    pub(super) fn refresh_pending_pr_checks(&mut self) {
        if self.review.pr_gh.is_some() {
            return;
        }
        let Some(view) = self.editor.pr_review.as_ref() else {
            return;
        };
        if !view.has_pending_checks() || view.pr.url.is_empty() {
            return;
        }
        let now = std::time::Instant::now();
        match self.review.pr_checks_polled {
            Some(at) if now.duration_since(at) < PR_CHECKS_POLL => return,
            // The first sight of a pending tab starts the clock.
            None => {
                self.review.pr_checks_polled = Some(now);
                return;
            }
            Some(_) => {}
        }
        self.review.pr_checks_polled = Some(now);
        let url = view.pr.url.clone();
        let args = crate::pr_review::view_args(&url);
        self.spawn_pr_gh(PrGhJob::Checks { url }, args);
    }

    /// Apply a finished review `gh` call. Returns true when it changed what
    /// is on screen.
    pub(super) fn poll_pr_gh(&mut self) -> bool {
        let synced = self.poll_pr_viewed();
        self.refresh_pending_pr_checks();
        let Some((_, rx)) = self.review.pr_gh.as_ref() else {
            return synced;
        };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(std::sync::mpsc::TryRecvError::Empty) => return synced,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err(String::from("gh stopped without answering"))
            }
        };
        let Some((job, _)) = self.review.pr_gh.take() else {
            return synced;
        };
        match job {
            PrGhJob::View { selector } => {
                match result.and_then(|json| crate::pr_review::parse_pr(&json)) {
                    Ok(pr) => {
                        let key = crate::pr_review::review_key(&pr);
                        self.open_pr_review(pr, key);
                        self.start_pr_viewed_fetch();
                    }
                    Err(why) => self.status = format!("Could not load PR {selector}: {why}"),
                }
            }
            PrGhJob::Diff { path } => match result {
                Ok(patch) => {
                    let Some(view) = self.editor.pr_review.as_mut() else {
                        return true;
                    };
                    view.diff = Some(crate::pr_review::split_diff_by_file(&patch));
                    self.open_pr_diff_section(&path);
                }
                Err(why) => self.status = format!("gh pr diff failed: {why}"),
            },
            PrGhJob::List => {
                use crate::widgets::list_picker::{ListPicker, ListPurpose, ListRow, PR_BY_NUMBER};
                let items = result.and_then(|json| crate::pr_review::parse_pr_list(&json));
                let items = match items {
                    Ok(items) if !items.is_empty() => items,
                    other => {
                        self.open_pr_number_prompt();
                        if let Err(why) = other {
                            self.status = format!("Could not list pull requests: {why}");
                        }
                        return true;
                    }
                };
                let mut rows: Vec<ListRow> = items
                    .into_iter()
                    .map(|p| ListRow {
                        id: p.url,
                        label: format!(
                            "#{:<5} {}{}  ({})",
                            p.number,
                            if p.draft { "[draft] " } else { "" },
                            p.title,
                            p.author
                        ),
                    })
                    .collect();
                rows.push(ListRow {
                    id: PR_BY_NUMBER.to_string(),
                    label: String::from("Another pull request by number or URL…"),
                });
                self.status.clear();
                self.replace_list_picker(ListPicker::new(
                    ListPurpose::ReviewPullRequest,
                    String::from("Review Pull Request"),
                    rows,
                ));
            }
            PrGhJob::Checks { url } => {
                // A failed re-read changes nothing: the next one retries.
                let Ok(pr) = result.and_then(|json| crate::pr_review::parse_pr(&json)) else {
                    return false;
                };
                let Some(view) = self.editor.pr_review.as_mut().filter(|v| v.pr.url == url) else {
                    return false;
                };
                let was_pending = view.has_pending_checks();
                view.pr.checks = pr.checks;
                view.move_selection(0);
                if was_pending && !view.has_pending_checks() {
                    self.status = format!("PR #{}: every check has finished", view.pr.number);
                }
            }
            PrGhJob::Log { name } => {
                let channel = "PR Checks";
                crate::output::clear(channel);
                // A failed fetch's reason goes where the log would have.
                let text = result.unwrap_or_else(|why| why);
                for line in text.lines() {
                    crate::output::push(channel, crate::output::OutputLevel::Info, line);
                }
                self.status = format!("{name}: log in OUTPUT > {channel}");
            }
        }
        true
    }

    /// PULL REQUEST tab keys (#365).
    pub(super) fn handle_pr_review_key(&mut self, key: KeyEvent) {
        let Some(view) = self.editor.pr_review.as_mut() else {
            return;
        };
        let page = (view.rows_visible as isize).max(1);
        match key.code {
            KeyCode::Down | KeyCode::Char('j') => view.move_selection(1),
            KeyCode::Up | KeyCode::Char('k') => view.move_selection(-1),
            KeyCode::PageDown => view.move_selection(page),
            KeyCode::PageUp => view.move_selection(-page),
            KeyCode::Home => view.selected = 0,
            KeyCode::End => view.move_selection(isize::MAX / 2),
            KeyCode::Char(' ') => {
                let Some(path) = view.selected_file().map(|f| f.path.clone()) else {
                    return;
                };
                let store_path = Self::pr_viewed_path();
                let mut store = crate::pr_review::ViewedStore::load(&store_path);
                let now = store.toggle(&view.key, &path);
                if let Err(e) = store.save(&store_path) {
                    self.status = format!("Could not save the viewed mark: {e}");
                }
                // The mark flips at once; GitHub hears about it off the UI
                // thread, or once its viewed state has loaded.
                match view.github_id.clone() {
                    Some(pr_id) => {
                        let write = PrViewedWrite {
                            key: view.key.clone(),
                            pr_id,
                            path: path.clone(),
                            viewed: now,
                        };
                        // The fields directly, as `view` still borrows the
                        // editor: what `queue_pr_viewed_write` does.
                        self.review.pr_viewed_seq += 1;
                        self.review.pr_viewed_touched.insert(
                            (write.key.clone(), write.path.clone()),
                            self.review.pr_viewed_seq,
                        );
                        self.review.pr_viewed_queue.push_back(write);
                    }
                    None if self
                        .review
                        .pr_viewed_fetch
                        .as_ref()
                        .is_some_and(|(k, _, _)| *k == view.key) =>
                    {
                        view.unsynced.insert(path.clone());
                    }
                    None => {}
                }
                if now {
                    view.viewed.insert(path);
                } else {
                    view.viewed.remove(&path);
                }
                view.move_selection(1);
            }
            KeyCode::Enter => {
                if view.selected_check().is_some() {
                    self.show_pr_check_log();
                } else {
                    self.open_pr_file_diff();
                }
            }
            KeyCode::Char('l') => self.show_pr_check_log(),
            KeyCode::Char('c') => self.checkout_pr_head(),
            KeyCode::Char('r') => {
                // By URL, so a PR opened from another repository refreshes
                // as itself.
                let selector = if view.pr.url.is_empty() {
                    view.pr.number.to_string()
                } else {
                    view.pr.url.clone()
                };
                self.start_pr_review(selector);
            }
            KeyCode::Esc | KeyCode::Char('q') => {
                let n = view.pr.number;
                self.editor.close_active();
                self.status = format!("Left review of PR #{n}");
                self.leave_pr_checkout();
            }
            _ => {}
        }
    }

    /// Check the reviewed pull request's head out into a sibling worktree
    /// and add it to the workspace (#365), so its code has the language
    /// server, go-to-definition and tests. Fetching runs off the UI thread.
    pub(super) fn checkout_pr_head(&mut self) {
        let Some(view) = self.editor.pr_review.as_ref() else {
            return;
        };
        if self.review.pr_checkout_rx.is_some() {
            self.status = String::from("A pull request checkout is already fetching");
            return;
        }
        let number = view.pr.number;
        let slug = view.key.split('#').next().unwrap_or_default().to_string();
        // What review mode last checked out there, the one HEAD a refresh
        // may move away from without stranding commits.
        let previous = self
            .review
            .pr_checkout
            .as_ref()
            .filter(|c| c.number == number)
            .map(|c| c.oid.clone());
        let repo = self.workspace_root().to_path_buf();
        let Some(path) = crate::git::pr_worktree_path(&repo, number) else {
            self.status = format!(
                "No place beside {} to check PR #{number} out",
                repo.display()
            );
            return;
        };
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let remote = crate::git::remote_for_slug(&repo, &slug);
            // Canonical, like the workspace roots it is added to and later
            // removed from.
            let result = crate::git::checkout_pr_worktree(
                &repo,
                &remote,
                number,
                &path,
                previous.as_deref(),
            )
            .map(|wt| (path.canonicalize().unwrap_or(path), wt));
            let _ = tx.send(result);
        });
        self.review.pr_checkout_rx = Some((number, rx));
        self.status = format!("Fetching PR #{number}…");
    }

    /// Apply a finished pull request checkout. Returns true when it changed
    /// what is on screen.
    pub(super) fn poll_pr_checkout(&mut self) -> bool {
        let Some((number, rx)) = self.review.pr_checkout_rx.as_ref() else {
            return false;
        };
        let number = *number;
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err(String::from("the checkout stopped without answering"))
            }
        };
        self.review.pr_checkout_rx = None;
        match result {
            Ok((path, wt)) => {
                let mut fresh = PrCheckout {
                    number,
                    path,
                    oid: wt.oid,
                    created: wt.created,
                };
                // Review closed, or another PR opened, while this fetched:
                // no review owns it, so it is settled like a left one.
                if self.editor.pr_review.as_ref().map(|v| v.pr.number) != Some(number) {
                    let outcome = self.settle_pr_checkout(fresh);
                    self.status = format!(
                        "PR #{number}'s checkout finished after its review closed; {outcome}"
                    );
                    return true;
                }
                match self.review.pr_checkout.take() {
                    // A refresh of the same checkout: still review mode's
                    // if review mode made it.
                    Some(old) if old.number == number => fresh.created |= old.created,
                    // Another PR's: settled before this one replaces it.
                    Some(old) => {
                        let _ = self.settle_pr_checkout(old);
                    }
                    None => {}
                }
                let short: String = fresh.oid.chars().take(8).collect();
                let message = if fresh.created {
                    format!(
                        "PR #{number} checked out at {short} in {} — leaving review removes it if nothing changed",
                        fresh.path.display()
                    )
                } else {
                    format!(
                        "PR #{number} checked out at {short} in the existing {}, which leaving review keeps",
                        fresh.path.display()
                    )
                };
                if self.roots.iter().any(|r| r == fresh.path) {
                    self.status = message;
                } else {
                    self.load_workspace(
                        workspace_load::Request::Add(fresh.path.clone()),
                        true,
                        Some(Box::new(move |app| app.status = message)),
                    );
                }
                self.review.pr_checkout = Some(fresh);
            }
            Err(why) => self.status = format!("Could not check out PR #{number}: {why}"),
        }
        true
    }

    /// Remove a pull request checkout review mode no longer needs, with its
    /// workspace folder and panes, unless something in it is worth keeping:
    /// a worktree that existed before review, an unsaved editor tab under
    /// it, edits or build output on disk, or new commits. Says which.
    pub(super) fn settle_pr_checkout(&mut self, checkout: PrCheckout) -> String {
        let PrCheckout {
            path, oid, created, ..
        } = checkout;
        if matches!(self.workspace_load.as_ref().map(|load| &load.request),
            Some(workspace_load::Request::Add(p)) if p == &path)
        {
            self.cancel_workspace_load();
        }
        if !path.exists() {
            return String::from("its checkout is already gone");
        }
        let kept = |why: &str| format!("kept its checkout at {}: {why}", path.display());
        if !created {
            return kept("it existed before review");
        }
        if let Some(file) = self.unsaved_file_under(&path) {
            return kept(&format!("{file} has unsaved changes"));
        }
        if let Some(why) = crate::git::pr_worktree_keep_reason(&path, &oid) {
            return kept(&why);
        }
        match crate::git::remove_worktree_lane(&path) {
            Ok(()) => {
                self.close_lane_panes(&path);
                if self.roots.iter().any(|r| r == path) {
                    self.remove_workspace_folder(path);
                }
                String::from("removed its checkout")
            }
            Err(why) => format!("could not remove {}: {why}", path.display()),
        }
    }

    /// Leaving review mode (#365): remove the pull request's checkout and
    /// its workspace folder, unless it holds work — edits, build output or
    /// new commits — which stay, with the reason in the status.
    pub(super) fn leave_pr_checkout(&mut self) {
        let Some(checkout) = self.review.pr_checkout.take() else {
            return;
        };
        let number = checkout.number;
        let outcome = self.settle_pr_checkout(checkout);
        self.status = format!("Left review of PR #{number}; {outcome}");
    }

    /// The selected file's section of the PR's patch, side by side. The
    /// patch is fetched once per tab with `gh pr diff`, off the UI thread.
    pub(super) fn open_pr_file_diff(&mut self) {
        let Some(view) = self.editor.pr_review.as_ref() else {
            return;
        };
        let Some(path) = view.selected_file().map(|f| f.path.clone()) else {
            return;
        };
        if view.diff.is_some() {
            self.open_pr_diff_section(&path);
            return;
        }
        let selector = if view.pr.url.is_empty() {
            view.pr.number.to_string()
        } else {
            view.pr.url.clone()
        };
        self.status = format!("Fetching the diff of PR #{}…", view.pr.number);
        self.spawn_pr_gh(
            PrGhJob::Diff { path },
            vec![String::from("pr"), String::from("diff"), selector],
        );
    }

    /// Open `path`'s section of the fetched patch in a diff tab.
    pub(super) fn open_pr_diff_section(&mut self, path: &str) {
        let Some(view) = self.editor.pr_review.as_ref() else {
            return;
        };
        let n = view.pr.number;
        let Some(section) = view.diff.as_ref().and_then(|d| d.get(path)).cloned() else {
            self.status = format!("{path} has no textual diff (binary or too large)");
            return;
        };
        let label = PathBuf::from(format!("PR #{n}: {path}"));
        match self.editor.open_git_diff_side_by_side(&label, &section) {
            Ok(()) => self.status = format!("PR #{n}: {path}"),
            Err(e) => self.status = format!("Could not open the diff: {e}"),
        }
    }

    /// Put the selected (or first failing) check's failing-step log in
    /// OUTPUT > PR Checks.
    pub(super) fn show_pr_check_log(&mut self) {
        let Some(view) = self.editor.pr_review.as_ref() else {
            return;
        };
        let check = view.selected_check().or_else(|| {
            view.pr
                .checks
                .iter()
                .find(|c| c.state == crate::pr_review::CheckState::Fail)
        });
        let Some(check) = check.cloned() else {
            self.status = String::from("No failing check");
            return;
        };
        let Some((run, job)) = check.url.as_deref().and_then(crate::pr_review::run_and_job) else {
            self.status = format!(
                "{} is not a GitHub Actions check; its page: {}",
                check.name,
                check.url.unwrap_or_default()
            );
            return;
        };
        self.status = format!("Fetching the log of {}…", check.name);
        self.spawn_pr_gh(
            PrGhJob::Log { name: check.name },
            crate::pr_review::log_args(run, job),
        );
    }
}
