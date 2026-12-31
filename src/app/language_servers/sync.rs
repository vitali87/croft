//! Keeping the language servers in step with the open files: each tab's document opened,
//! changed and closed on its servers, the notice when shellcheck is missing, re-opening the
//! files a just-installed server covers, filing each server's diagnostics, the
//! workspace-diagnostics refresh, and Language Servers: Restart All and Restart for This
//! File.

use super::*;
use crate::highlight::LangKind;

impl App {
    pub(in crate::app) fn scoped_lsp_settings(&self) -> crate::lsp::settings::Settings {
        crate::lsp::settings::for_problem_scope(
            &self.lsp.settings,
            self.problems.scope == crate::widgets::problems::ProblemScope::WholeProject,
        )
    }

    pub(in crate::app) fn configure_language_servers(&self) {
        if let Some(manager) = &self.lsp.manager {
            manager.configure(&self.scoped_lsp_settings());
        }
    }

    /// Per-tick LSP doc sync. Diffs every text-buffer tab's edit_seq
    /// against `lsp_last_seen` and forwards did_open / did_change /
    /// did_close to the LspManager. Building the document text only
    /// happens when a tab's edit_seq has actually moved, so the cost
    /// scales with edits, not with frames. The text keeps the file's final
    /// newline (#911), or every formatter adds one the save doubles.
    pub fn sync_lsp(&mut self) {
        let Some(lsp) = self.lsp.manager.as_ref() else {
            return;
        };
        // A language server that exited was restarted (#694). It knows no
        // documents, so forget which ones were sent: every open tab goes out
        // again as a fresh open below, as it does for a new manager.
        if lsp.take_servers_restarted() {
            self.lsp.last_seen.clear();
            self.lsp.last_seen_tab.clear();
            self.lsp.progress.clear();
            #[cfg(not(test))]
            {
                self.lsp.pending_decorations.clear();
                self.lsp.inlay_viewport.clear();
            }
        }
        // Drain debounced heavy decoration RPCs (`semanticTokens`, `inlayHint`,
        // `documentLink`, `foldingRange`, `documentColor`) whose 150 ms typing
        // quiet window has elapsed.
        #[cfg(not(test))]
        {
            const LSP_DECORATION_DEBOUNCE: std::time::Duration =
                std::time::Duration::from_millis(150);
            if !self.lsp.pending_decorations.is_empty() {
                let now = std::time::Instant::now();
                let due: Vec<(PathBuf, u64, u32, lsp_types::Position, bool)> = self
                    .lsp
                    .pending_decorations
                    .iter()
                    .filter(|(_, (_, _, _, _, at))| {
                        now.duration_since(*at) >= LSP_DECORATION_DEBOUNCE
                    })
                    .map(|(p, &(seq, start, end, partial, _))| {
                        (p.clone(), seq, start, end, partial)
                    })
                    .collect();
                for (path, seq, hint_start, hint_end, hint_partial) in due {
                    self.lsp.pending_decorations.remove(&path);
                    if self.lsp.last_seen.get(&path).copied() != Some(seq) {
                        continue;
                    }
                    let Some(lsp) = self.lsp.manager.as_ref() else {
                        break;
                    };
                    lsp.request_semantic_tokens(path.clone(), seq);
                    if self.inlay_hints_enabled_for(path_scope_id(&path)) {
                        if hint_partial {
                            self.lsp
                                .inlay_viewport
                                .insert(path.clone(), (seq, hint_start, hint_end.line));
                        }
                        lsp.request_inlay_hints_range(
                            path.clone(),
                            hint_start,
                            hint_end,
                            seq,
                            hint_partial,
                        );
                    }
                    lsp.request_document_links(path.clone(), seq);
                    lsp.request_folding_ranges(path.clone(), seq);
                    lsp.request_document_colors(path, seq);
                }
            }
            // Scroll-aware viewport inlay-hint re-query for large files:
            // O(1) zero-allocation check when the visible rows stay inside the
            // last-queried padded window.
            if !self.editor.has_non_text_view()
                && self.editor.lines.len() > INLAY_WINDOW_LINE_THRESHOLD
                && let Some(path) = self.editor.path.as_deref()
                && self.lsp.last_seen.get(path) == Some(&self.editor.edit_seq)
                && !self.lsp.pending_decorations.contains_key(path)
                && self.inlay_hints_enabled_for(path_scope_id(path))
            {
                let seq = self.editor.edit_seq;
                let last_line = self.editor.lines.len().saturating_sub(1) as u32;
                let vis_lo = self.editor.scroll as u32;
                let vis_hi = (self.editor.scroll + self.editor.page_size())
                    .min(self.editor.lines.len().saturating_sub(1))
                    as u32;
                let need_requery = match self.lsp.inlay_viewport.get(path) {
                    Some(&(cached_seq, lo, hi)) if cached_seq == seq => {
                        (lo > 0 && vis_lo < lo.saturating_add(INLAY_WINDOW_REQUERY_MARGIN))
                            || (hi < last_line
                                && vis_hi.saturating_add(INLAY_WINDOW_REQUERY_MARGIN) > hi)
                    }
                    _ => true,
                };
                if need_requery {
                    let (lo, end, partial) = inlay_hint_range_for_editor(&self.editor);
                    let path_owned = path.to_path_buf();
                    self.lsp
                        .inlay_viewport
                        .insert(path_owned.clone(), (seq, lo, end.line));
                    if let Some(lsp) = self.lsp.manager.as_ref() {
                        lsp.request_inlay_hints_range(path_owned, lo, end, seq, partial);
                    }
                }
            }
        }
        if !self.lsp_sync_has_work() {
            return;
        }
        self.share_picked_modes();
        for path in self.switched_language_routes() {
            self.retire_language_route(&path);
        }
        let mut current: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        enum DocPayload {
            Open(String),
            ChangeFull(String),
            ChangeLine { row: usize, line: String },
        }
        // `(payload, path, tab_id, (language, manual), seq, viewport_sem, hint_range)`.
        type DocSync = (
            DocPayload,
            PathBuf,
            u64,
            (crate::lsp::Language, bool),
            u64,
            Option<(u32, lsp_types::Position)>,
            (u32, lsp_types::Position, bool),
        );
        let mut to_send: Vec<DocSync> = Vec::new();
        let mut docs = Vec::new();
        for (tab, lang) in self.lsp_doc_tabs() {
            let Some(path) = tab.path.as_ref() else {
                continue;
            };
            let first = current.insert(path.clone());
            // The server holds a proposal's text for this file while it is
            // checked (#347), or a non-primary split's text while a format
            // request for that split is in flight (#1089); the primary buffer
            // goes back once the check or format finishes.
            let held = self
                .approval_check
                .as_ref()
                .is_some_and(|c| &c.path == path)
                || self.format_request_held_path.as_deref() == Some(path.as_path());
            docs.push((path.clone(), tab.edit_seq, lang, first && !held));
            if !first || held {
                continue;
            }
            let seq = tab.edit_seq;
            let prev = self.lsp.last_seen.get(path).copied();
            let hint_range = inlay_hint_range_for_editor(tab);
            match prev {
                None => {
                    // A small look-ahead past the visible rows keeps colour
                    // stable through the first nudge of the scroll wheel
                    // before the full-document reply lands. Cached semantic
                    // tokens are loaded off the UI thread by `open_doc_with_language`
                    // on Tokio's blocking pool (see `crate::lsp::semantic_cache`).
                    let start = tab.scroll as u32;
                    let end = tab.lsp_rows_end((tab.scroll + tab.page_size() + 16) as u32);
                    to_send.push((
                        DocPayload::Open(tab.document_text()),
                        path.clone(),
                        tab.tab_id,
                        (lang, tab.language_picked_by_hand()),
                        seq,
                        Some((start, end)),
                        hint_range,
                    ));
                }
                Some(p) if p != seq => {
                    let payload = if self.lsp.last_seen_tab.get(path) == Some(&tab.tab_id)
                        && let Some((row, line)) = tab.lsp_single_line_patch(p)
                    {
                        DocPayload::ChangeLine { row, line }
                    } else {
                        DocPayload::ChangeFull(tab.document_text())
                    };
                    to_send.push((
                        payload,
                        path.clone(),
                        tab.tab_id,
                        (lang, tab.language_picked_by_hand()),
                        seq,
                        None,
                        hint_range,
                    ));
                }
                _ => {}
            }
        }
        let lsp = match self.lsp.manager.as_ref() {
            Some(l) => l,
            None => return,
        };
        // Only when bash-language-server is registered: a disabled
        // `lsp-bash` lints nothing, with or without shellcheck.
        let opened_shell = to_send.iter().any(|(payload, _, _, (lang, _), ..)| {
            matches!(payload, DocPayload::Open(_)) && *lang == crate::lsp::Language::BASH
        }) && lsp.server_registered(crate::lsp::Language::BASH, BASH_SERVER);
        for (
            payload,
            path,
            tab_id,
            (lang, manual),
            seq,
            viewport,
            (hint_start, hint_end, hint_partial),
        ) in to_send
        {
            match payload {
                DocPayload::Open(text) => {
                    self.lsp.routes.insert(path.clone(), lang);
                    lsp.open_doc_with_language(
                        path.clone(),
                        text,
                        manual.then_some(lang),
                        Some(seq),
                    );
                    // Paint the visible lines first: ty answers a viewport range
                    // query in tens of ms even on a cold workspace, so on-screen
                    // code colours immediately while the full request fills in the
                    // rest. The editor refuses to let this range batch overwrite
                    // the full one when it arrives.
                    if let Some((start, end)) = viewport {
                        lsp.request_semantic_tokens_range(path.clone(), start, end, seq);
                    }
                    lsp.request_semantic_tokens(path.clone(), seq);
                    if self.inlay_hints_enabled_for(path_scope_id(&path)) {
                        #[cfg(not(test))]
                        if hint_partial {
                            self.lsp
                                .inlay_viewport
                                .insert(path.clone(), (seq, hint_start, hint_end.line));
                        }
                        lsp.request_inlay_hints_range(
                            path.clone(),
                            hint_start,
                            hint_end,
                            seq,
                            hint_partial,
                        );
                    }
                    lsp.request_document_links(path.clone(), seq);
                    lsp.request_folding_ranges(path.clone(), seq);
                    lsp.request_document_colors(path.clone(), seq);
                }
                DocPayload::ChangeFull(text) => {
                    lsp.change_doc_seq(path.clone(), text, seq);
                    #[cfg(not(test))]
                    {
                        // Debounce heavy whole-document decoration requests during
                        // rapid typing while `didChange` keeps completion/hover live.
                        self.lsp.pending_decorations.insert(
                            path.clone(),
                            (
                                seq,
                                hint_start,
                                hint_end,
                                hint_partial,
                                std::time::Instant::now(),
                            ),
                        );
                    }
                    #[cfg(test)]
                    {
                        lsp.request_semantic_tokens(path.clone(), seq);
                        if self.inlay_hints_enabled_for(path_scope_id(&path)) {
                            lsp.request_inlay_hints_range(
                                path.clone(),
                                hint_start,
                                hint_end,
                                seq,
                                hint_partial,
                            );
                        }
                        lsp.request_document_links(path.clone(), seq);
                        lsp.request_folding_ranges(path.clone(), seq);
                        lsp.request_document_colors(path.clone(), seq);
                    }
                }
                DocPayload::ChangeLine { row, line } => {
                    lsp.change_doc_line_seq(path.clone(), row, line, seq);
                    #[cfg(not(test))]
                    {
                        self.lsp.pending_decorations.insert(
                            path.clone(),
                            (
                                seq,
                                hint_start,
                                hint_end,
                                hint_partial,
                                std::time::Instant::now(),
                            ),
                        );
                    }
                    #[cfg(test)]
                    {
                        lsp.request_semantic_tokens(path.clone(), seq);
                        if self.inlay_hints_enabled_for(path_scope_id(&path)) {
                            lsp.request_inlay_hints_range(
                                path.clone(),
                                hint_start,
                                hint_end,
                                seq,
                                hint_partial,
                            );
                        }
                        lsp.request_document_links(path.clone(), seq);
                        lsp.request_folding_ranges(path.clone(), seq);
                        lsp.request_document_colors(path.clone(), seq);
                    }
                }
            }
            self.lsp.last_seen_tab.insert(path.clone(), tab_id);
            self.lsp.last_seen.insert(path, seq);
        }
        let closed: Vec<PathBuf> = self
            .lsp
            .last_seen
            .keys()
            .filter(|p| !current.contains(*p))
            .cloned()
            .collect();
        let mut dropped_any = false;
        for p in closed {
            lsp.close_doc(p.clone());
            self.lsp.last_seen.remove(&p);
            self.lsp.last_seen_tab.remove(&p);
            self.lsp.routes.remove(&p);
            #[cfg(not(test))]
            {
                self.lsp.pending_decorations.remove(&p);
                self.lsp.inlay_viewport.remove(&p);
            }
            // Drop the closed file's diagnostics so the store doesn't grow
            // unbounded across a long session of opening and closing files.
            dropped_any |= self.lsp.diagnostics.remove(&p).is_some();
            // Reopening asks for its lenses again anyway.
            self.code_lens_requested.remove(&p);
        }
        // bash-language-server lints only through shellcheck and says so
        // only in its log (#1511): tell the user once, when a shell script
        // first reaches it, rather than leave PROBLEMS empty and silent.
        if opened_shell && !self.shell_lint_notice_shown {
            self.shell_lint_notice_shown = true;
            if !tool_on_path("shellcheck", self.tool_search_path.as_deref()) {
                self.status = String::from(SHELLCHECK_MISSING);
            }
        }
        // A closed file's problems must leave the PROBLEMS panel too.
        // Under Open Files scope the panel also depends on WHICH buffers are
        // open, so a tab opening or closing changes the answer even when no
        // diagnostic moved — rebuild when that set shifts (#256).
        let open_now: std::collections::BTreeSet<PathBuf> = self.open_buffer_paths();
        let open_changed = open_now != self.problems_open_set;
        if open_changed {
            self.problems_open_set = open_now;
        }
        let scope_depends_on_open_set =
            self.problems.scope == crate::widgets::problems::ProblemScope::OpenFiles;
        if dropped_any || (open_changed && scope_depends_on_open_set) {
            self.rebuild_problems();
            self.refresh_problems_badge();
        }
        self.lsp.synced = Some(crate::app::language_servers::LspSynced {
            docs,
            held: self.approval_check.as_ref().map(|c| {
                let seen = self.lsp.last_seen.get(&c.path).copied();
                (c.path.clone(), seen)
            }),
            format_held: self.format_request_held_path.as_ref().map(|p| {
                let seen = self.lsp.last_seen.get(p).copied();
                (p.clone(), seen)
            }),
            seen: self.lsp.last_seen.len(),
            buffers: self.buffer_paths().map(Path::to_path_buf).collect(),
        });
    }

    /// Give a file's hand-picked mode to its tabs that have none (#1066). A
    /// tab opened later in another group starts on Auto Detect, and would
    /// open a Plain Text file on the server its name suggests.
    fn share_picked_modes(&mut self) {
        let picked: std::collections::HashMap<PathBuf, Option<LangKind>> = self
            .editor_layout
            .all_groups(&self.editor)
            .flat_map(|group| group.editors.iter())
            .filter(|tab| tab.language_picked_by_hand() && !tab.has_non_text_view())
            .filter_map(|tab| Some((tab.path.clone()?, tab.language())))
            .collect();
        if picked.is_empty() {
            return;
        }
        for tab in self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|group| group.editors.iter_mut())
            .filter(|tab| !tab.language_picked_by_hand() && !tab.has_non_text_view())
        {
            if let Some(mode) = tab.path.as_ref().and_then(|path| picked.get(path)) {
                tab.pick_language(*mode);
            }
        }
    }

    /// The open files whose tab now asks for another language than the one
    /// their server was sent (#1066): the opening line was edited, a mode was
    /// picked, or another split speaks for the file. A file a proposal check
    /// or a format request holds waits until that ends.
    fn switched_language_routes(&self) -> Vec<PathBuf> {
        let mut now: std::collections::HashMap<&Path, (crate::lsp::Language, bool)> =
            std::collections::HashMap::new();
        for (tab, lang) in self.lsp_doc_tabs() {
            if let Some(path) = tab.path.as_deref() {
                now.entry(path)
                    .or_insert((lang, tab.language_picked_by_hand()));
            }
        }
        let checked = self.approval_check.as_ref().map(|c| c.path.as_path());
        let formatting = self.format_request_held_path.as_deref();
        self.lsp
            .last_seen
            .keys()
            .filter(|path| ![checked, formatting].contains(&Some(path.as_path())))
            .filter(
                |path| match (self.lsp.routes.get(*path), now.get(path.as_path())) {
                    (Some(sent), Some((lang, _))) => sent != lang,
                    // A check opened it by its name alone.
                    (None, Some((_, by_hand))) => *by_hand,
                    // No server serves it now; a closed tab is not a switch.
                    (_, None) => self.buffer_paths().any(|open| open == path.as_path()),
                },
            )
            .cloned()
            .collect()
    }

    /// Close `path` on the language server it was opened on, and drop
    /// everything that server said about it or was still asked (#1066), in
    /// every tab that shows it. The next sync opens it on its new server.
    pub(in crate::app) fn retire_language_route(&mut self, path: &Path) {
        if let Some(lsp) = self.lsp.manager.as_ref() {
            lsp.close_doc(path.to_path_buf());
        }
        self.lsp.last_seen.remove(path);
        self.lsp.last_seen_tab.remove(path);
        if let Some(lang) = self.lsp.routes.remove(path) {
            let retired = self.lsp.retired_routes.entry(path.to_path_buf());
            let retired = retired.or_default();
            if !retired.contains(&lang) {
                retired.push(lang);
            }
        }
        #[cfg(not(test))]
        {
            self.lsp.pending_decorations.remove(path);
            self.lsp.inlay_viewport.remove(path);
        }
        if self.lsp.diagnostics.remove(path).is_some() {
            self.rebuild_problems();
            self.refresh_problems_badge();
        }
        self.code_lens_requested.remove(path);
        self.on_type_request.take_if(|request| request.path == path);
        if self.linked_request.take_if(|r| r.path == path).is_some() {
            self.linked_observed = None;
            self.linked_asked = false;
        }
        for tab in self
            .editor_layout
            .all_groups_mut(&mut self.editor)
            .flat_map(|group| group.editors.iter_mut())
            .filter(|tab| tab.path.as_deref() == Some(path))
        {
            tab.leave_language_server();
        }
    }

    /// Whether `u` is what a server the open file at its path has left had to
    /// say (#1066): it was pushed about text sent under a Language Mode no tab
    /// of the file is in any more. A server of the current mode, a file no tab
    /// holds, a pull (withdrawn with the document) and a withdrawal all pass.
    pub(in crate::app) fn reported_by_retired_route(
        &mut self,
        u: &crate::lsp::manager::DiagnosticsUpdate,
    ) -> bool {
        if u.pulled || u.diagnostics.is_empty() {
            return false;
        }
        let Some(retired) = self.lsp.retired_routes.get(&u.path) else {
            return false;
        };
        let Some(lsp) = self.lsp.manager.as_ref() else {
            return false;
        };
        let mut open = false;
        for tab in self
            .editor_layout
            .all_groups(&self.editor)
            .flat_map(|group| group.iter_tabs())
            .filter(|tab| tab.path.as_ref() == Some(&u.path) && !tab.has_non_text_view())
        {
            open = true;
            if tab_lsp_language(tab).is_some_and(|lang| lsp.server_registered(lang, &u.server)) {
                return false;
            }
        }
        if !open {
            self.lsp.retired_routes.remove(&u.path);
            return false;
        }
        retired
            .iter()
            .any(|&lang| lsp.server_registered(lang, &u.server))
    }

    /// The tabs whose text the language servers are sent, each file once
    /// by the first that holds it: text tabs with a file a server serves.
    /// `files_associations` count (#1574): a `.tpl` associated with HTML
    /// goes to the HTML server though its extension has none.
    ///
    /// A file and its symbol tabs (#369) share one group, each tab with its
    /// own `edit_seq`. One tab speaks for the path: the active tab when it
    /// holds that file (replies are applied where the seq matches), else the
    /// first. Judging each against the one `lsp_last_seen` entry made them
    /// take turns resending the whole text on every tick. Every split
    /// group's tabs count, the active group's first: a file held only in
    /// another group stays open with its unsaved text, so a rename computed
    /// for it fits the buffer it lands in, not the disk (#915).
    pub(super) fn lsp_doc_tabs(
        &self,
    ) -> impl Iterator<Item = (&crate::widgets::editor::Editor, crate::lsp::Language)> + '_ {
        self.editor_layout
            .all_groups(&self.editor)
            .flat_map(|group| {
                let active = group.active_index();
                let active_path = group.path.as_ref().filter(|_| !group.has_non_text_view());
                group
                    .iter_tabs()
                    .enumerate()
                    .filter(move |&(i, tab)| i == active || tab.path.as_ref() != active_path)
                    .map(|(_, tab)| tab)
            })
            .filter_map(|tab| {
                // Reviewing an untrusted answer must not start a language
                // server or pass the generated draft to an existing one.
                if tab.has_non_text_view()
                    || tab.path.is_none()
                    || (tab.scratch && self.pair.visuals.is_source(tab.tab_id))
                {
                    return None;
                }
                tab_lsp_language(tab).map(|lang| (tab, lang))
            })
    }

    /// Whether [`Self::sync_lsp`] has anything to do (#2062): whether any of
    /// what the last full sync worked from has moved since — a tab's file,
    /// language mode or edit seq, the file a proposal check holds back, an
    /// entry of `last_seen` (a server restart clears it, a check ending drops
    /// one), or which files are open for PROBLEMS. Each is compared in place,
    /// once per tab, so the usual pass, with nothing moved, allocates nothing;
    /// anything else runs the full sync, which works it all out as before.
    pub(in crate::app) fn lsp_sync_has_work(&self) -> bool {
        let Some(synced) = self.lsp.synced.as_ref() else {
            return true;
        };
        let held = self.approval_check.as_ref().map(|c| c.path.as_path());
        let held_same = match (&synced.held, held) {
            (None, None) => true,
            (Some((was, seen)), Some(now)) => {
                was == now && self.lsp.last_seen.get(now).copied() == *seen
            }
            _ => false,
        };
        let format_held = self.format_request_held_path.as_deref();
        let format_held_same = match (&synced.format_held, format_held) {
            (None, None) => true,
            (Some((was, seen)), Some(now)) => {
                was == now && self.lsp.last_seen.get(now).copied() == *seen
            }
            _ => false,
        };
        let docs_same = self
            .lsp_doc_tabs()
            .map(|(tab, lang)| (tab.path.as_deref(), tab.edit_seq, lang))
            .eq(synced
                .docs
                .iter()
                .map(|(path, seq, lang, _)| (Some(path.as_path()), *seq, *lang)));
        // The entries it left were exactly the spoken-for files at their
        // seqs, and the held-back file's: the same count, each still there
        // with its value, is the same map.
        let seen_same = self.lsp.last_seen.len() == synced.seen
            && synced
                .docs
                .iter()
                .filter(|(_, _, _, spoke)| *spoke)
                .all(|(path, seq, _, _)| self.lsp.last_seen.get(path) == Some(seq));
        let buffers_same = self
            .buffer_paths()
            .eq(synced.buffers.iter().map(PathBuf::as_path));
        !(held_same && format_held_same && docs_same && seen_same && buffers_same)
    }

    /// Re-pull whole-project diagnostics when a server asked us to via
    /// `workspace/diagnostic/refresh` (#533).
    ///
    /// Mirrors [`refresh_semantic_tokens_if_requested`], with one difference:
    /// there is nothing to aim it at. A pull covers the whole workspace, not
    /// the visible editors, which is the point - it is what puts problems from
    /// files no editor has open into PROBLEMS. The manager filters to the
    /// servers advertising `workspaceDiagnostics`, so a workspace whose
    /// servers all PUSH never sends a request.
    pub fn refresh_workspace_diagnostics_if_requested(&self) {
        let Some(lsp) = self.lsp.manager.as_ref() else {
            return;
        };
        if !lsp.take_diagnostic_refresh() {
            return;
        }
        lsp.request_workspace_diagnostics();
    }
}

impl App {
    /// "Language Servers: Restart All" (#1621): stop every server and start
    /// a fresh manager at the same roots, as a re-root does, without
    /// quitting croft. The next sync re-opens every tab against the new
    /// servers, which publish their diagnostics afresh.
    pub(in crate::app) fn restart_language_servers(&mut self) {
        if self.lsp.paused_for_build {
            self.status = String::from(LSP_PAUSED_FOR_BUILD);
            return;
        }
        // The old manager's Drop waits for its servers; off the UI thread.
        if let Some(old) = self.lsp.manager.take() {
            fs_watch::offload_drop(old);
        }
        // A format-on-save in flight dies with its server; save unformatted,
        // as when a reply fails. Its hold on the file's server text goes
        // with it, so the new servers are sent the file (#1089).
        if self.abandon_format_request() {
            self.complete_pending_save();
        }
        self.lsp.manager = match crate::lsp::LspManager::new_with_disabled(
            self.workspace_root().to_path_buf(),
            &self.disabled_extensions,
            false,
        ) {
            Ok(m) => {
                m.configure(&self.scoped_lsp_settings());
                m.set_extra_roots(self.roots.iter().skip(1).map(Path::to_path_buf).collect());
                Some(m)
            }
            Err(e) => {
                let msg = format!("Language servers could not restart: {e}");
                crate::output::push("Language Servers", crate::output::OutputLevel::Error, &msg);
                self.status = msg;
                None
            }
        };
        self.lsp.last_seen.clear();
        self.lsp.last_seen_tab.clear();
        self.lsp.progress.clear();
        #[cfg(not(test))]
        {
            self.lsp.pending_decorations.clear();
            self.lsp.inlay_viewport.clear();
        }
        // The new manager numbers semantic replies from 0 again.
        self.lsp.semantic_generation_seen.clear();
        self.lsp.diagnostics.clear();
        self.rebuild_problems();
        if self.lsp.manager.is_some() {
            let msg = "Restarted all language servers";
            crate::output::push("Language Servers", crate::output::OutputLevel::Info, msg);
            self.status = String::from(msg);
        }
    }

    /// "Language Servers: Restart for This File" (#1621): restart only the
    /// servers serving the active file, so rust-analyzer's index survives a
    /// restart of ruff. The manager re-opens the tabs once they are back.
    pub(in crate::app) fn restart_language_servers_for_file(&mut self) {
        if self.lsp.paused_for_build {
            self.status = String::from(LSP_PAUSED_FOR_BUILD);
            return;
        }
        let Some(path) = self.editor.path.clone() else {
            self.status = String::from("Restart for This File needs a file open in the editor");
            return;
        };
        let Some(lsp) = self.lsp.manager.as_ref() else {
            self.status =
                String::from("No language servers are running; Restart All starts them again");
            return;
        };
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let has_language = self.editor_language().is_some();
        if !has_language {
            self.status = format!("No language server serves {name}");
            return;
        }
        lsp.restart_servers_for(path.clone());
        self.status = format!("Restarting the language servers for {name}");
    }
}

/// Buffers longer than this line count request viewport-windowed inlay hints
/// (`+/- INLAY_WINDOW_PAD` lines) instead of whole-document hints, and
/// incrementally re-query as the user scrolls near a window edge.
#[cfg(not(test))]
pub(super) const INLAY_WINDOW_LINE_THRESHOLD: usize = 400;

/// Padding above and below the visible viewport for ranged inlay-hint queries.
#[cfg(not(test))]
const INLAY_WINDOW_PAD: usize = 100;

/// Distance from a cached inlay-hint window boundary that triggers a proactive
/// scroll re-query so hints stay populated before the user reaches the edge.
#[cfg(not(test))]
const INLAY_WINDOW_REQUERY_MARGIN: u32 = 20;

/// Compute `(start_line, end_position, is_partial)` for `tab`'s inlay-hint
/// request. Small files (and tests) request the whole document (`partial =
/// false`); large files request a padded window around `tab.scroll` (`partial
/// = true`) so servers avoid computing thousands of off-screen type hints.
pub(super) fn inlay_hint_range_for_editor(
    tab: &crate::widgets::editor::Editor,
) -> (u32, lsp_types::Position, bool) {
    #[cfg(not(test))]
    if tab.lines.len() > INLAY_WINDOW_LINE_THRESHOLD {
        let lo = tab.scroll.saturating_sub(INLAY_WINDOW_PAD) as u32;
        let hi_row = (tab.scroll + tab.page_size() + INLAY_WINDOW_PAD).min(tab.lines.len()) as u32;
        let end = tab.lsp_rows_end(hi_row);
        return (lo, end, true);
    }
    (0u32, tab.lsp_document_end(), false)
}

/// Effective LSP language for an editor tab (#1066):
/// - if the user picked a Language Mode by hand, honour that choice (`None` /
///   Plain Text means no language server; a language resolves via its VS Code
///   language id);
/// - otherwise resolve from `files_associations`, filename, extension and the
///   buffer's first line (shebang).
pub(in crate::app) fn tab_lsp_language(
    tab: &crate::widgets::editor::Editor,
) -> Option<crate::lsp::Language> {
    if tab.language_picked_by_hand() {
        let kind = tab.language()?;
        let id = crate::widgets::editor::language_scope_id(Some(kind));
        return crate::ext_manifest::languages::resolve(id);
    }
    let path = tab.path.as_deref()?;
    crate::lsp::manager::path_and_first_line_to_language(
        path,
        tab.lines.first().map(String::as_str),
    )
}

/// Whether `path` is a shell script, the files bash-language-server serves.
pub(in crate::app) fn is_shell_script(path: &Path) -> bool {
    crate::lsp::Language::from_path(path) == Some(crate::lsp::Language::BASH)
}

/// True when `lang` is served by one of the just-installed servers (#1066).
pub(in crate::app) fn just_installed_covers_lang(
    installed: &[crate::lsp::Language],
    lang: crate::lsp::Language,
) -> bool {
    installed
        .iter()
        .any(|&i| lsp_server_family(i) == lsp_server_family(lang))
}

/// Whether a program named `tool` is in one of `path_var`'s directories,
/// where a server croft starts would look for it.
pub(in crate::app) fn tool_on_path(tool: &str, path_var: Option<&std::ffi::OsStr>) -> bool {
    crate::proc::find::on_path_in(tool, path_var).is_some()
}

/// Collapse a language to the server "family" it shares a managed server with.
/// vtsls serves the whole TypeScript/JS family but reports its config language
/// as `TypeScript`, so all four map together; every other language is its own
/// family. Used to decide which open docs to re-open after a managed install.
pub(in crate::app) fn lsp_server_family(lang: crate::lsp::Language) -> crate::lsp::Language {
    lang.server_family()
}

/// True when `path`'s language is served by one of the just-installed servers,
/// so its LSP sync state should be dropped to force a re-open + re-probe.
pub(in crate::app) fn just_installed_covers_path(
    installed: &[crate::lsp::Language],
    path: &Path,
) -> bool {
    crate::lsp::Language::from_path(path)
        .is_some_and(|lang| just_installed_covers_lang(installed, lang))
}

/// File one server's diagnostics batch in the store. An empty batch is the
/// server saying "all clear" for its findings; a path no server reports on
/// any more leaves the store. Files never opened (a workspace pull, a
/// flycheck) and deleted ones used to keep an empty entry each for the rest
/// of the session (#694).
pub(in crate::app) fn store_diagnostics_update(
    store: &mut std::collections::HashMap<
        PathBuf,
        std::collections::HashMap<String, Vec<crate::lsp::manager::Diagnostic>>,
    >,
    u: crate::lsp::manager::DiagnosticsUpdate,
) {
    let key = diagnostics_store_key(&u);
    if u.diagnostics.is_empty() {
        if let Some(by_server) = store.get_mut(&u.path) {
            by_server.remove(&key);
            if by_server.is_empty() {
                store.remove(&u.path);
            }
        }
    } else {
        store.entry(u.path).or_default().insert(key, u.diagnostics);
    }
}
