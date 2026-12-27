//! The per-frame poll: draining what the adapters sent, the handshake, each message's
//! effect on the session, and which connection and capabilities user-facing requests
//! go to.

use super::*;

impl DapSession {
    /// The transport that user-facing operations (breakpoints, stepping, stack,
    /// variables, evaluate) target: the js-debug child once it exists, otherwise
    /// the parent. For stdio adapters there is only the parent.
    pub(super) fn active(&self) -> &DapTransport {
        self.child.as_ref().unwrap_or(&self.transport)
    }

    /// Drain everything the adapter(s) have sent, advance the handshake, and
    /// return the user-facing events. Non-blocking. For js-debug both the parent
    /// and the child connections are drained; `from_child` records which one a
    /// message came from so reverse requests are answered on the right socket.
    pub fn poll(&mut self) -> Vec<DapEvent> {
        let mut out = Vec::new();
        // Drain the parent first so a `startDebugging` request can open the child
        // before we try to drain it this same poll.
        while let Ok(msg) = self.transport.incoming.try_recv() {
            self.handle_message(msg, false, &mut out);
        }
        // Drain the child into a buffer first (handling a message borrows `self`
        // mutably, which can't coexist with holding the child's receiver).
        let mut child_msgs = Vec::new();
        self.child_polled = self.child_number;
        if let Some(child) = self.child.as_ref() {
            while let Ok(msg) = child.incoming.try_recv() {
                child_msgs.push(msg);
            }
        }
        for msg in child_msgs {
            self.handle_message(msg, true, &mut out);
        }
        out
    }

    /// Handle one decoded message from the parent (`from_child = false`) or the
    /// js-debug child (`from_child = true`), pushing any user-facing events.
    pub(super) fn handle_message(&mut self, msg: Value, from_child: bool, out: &mut Vec<DapEvent>) {
        // Reverse requests (adapter -> client) MUST be answered or the adapter
        // blocks. vscode-js-debug's `startDebugging` asks us to open the child
        // session. Only local terminal launches may ask us to run commands.
        // Decline `startDebugging` on a session with no child path (anything but
        // js-debug, see `initialize_request`): acknowledging it would promise
        // a subprocess session that never opens.
        if msg.get("type").and_then(Value::as_str) == Some("request") {
            if let Some(req) = start_debugging_request(&msg).filter(|_| self.js_server.is_some()) {
                let _ = self.transport.send(reverse_request_response(
                    req.request_seq,
                    "startDebugging",
                    true,
                ));
                self.open_child_session(&req.config, req.request.as_deref());
            } else if from_child && self.child_polled != self.child_number {
                // That child was replaced while its messages were handled:
                // its connection is closed, and no other gets its answers.
            } else if let Some(root) = self.terminal_root.as_deref()
                && (!from_child || self.child_gets_terminal)
                && let Some(req) =
                    run_in_terminal_request(&msg, from_child.then_some(self.child_polled), root)
            {
                out.push(DapEvent::RunInTerminal(req));
            } else if let (Some(seq), Some(command)) = (
                msg.get("seq").and_then(Value::as_i64),
                msg.get("command").and_then(Value::as_str),
            ) {
                let resp = reverse_request_response(seq, command, false);
                if from_child {
                    if let Some(c) = self.child.as_ref() {
                        let _ = c.send(resp);
                    }
                } else {
                    let _ = self.transport.send(resp);
                }
            }
            return;
        }
        // Responses: the only one we act on is `stackTrace`, which tells us the
        // file + line a `stopped` paused on.
        if msg.get("type").and_then(Value::as_str) == Some("response") {
            match msg.get("command").and_then(Value::as_str) {
                Some("stackTrace") => {
                    let req_seq = msg.get("request_seq").and_then(Value::as_i64);
                    if let Some(pending) = self.pending_pytest_exception_stop.as_mut() {
                        if pending.stack_trace_seq.is_none() || req_seq == pending.stack_trace_seq {
                            self.stack_frames = parse_stack_frames(&msg);
                            pending.stack_received = true;
                            self.resolve_pending_pytest_exception_stop(out);
                        }
                        return;
                    }
                    self.stack_frames = parse_stack_frames(&msg);
                    if let Some(top) = self.stack_frames.first() {
                        if let Some(path) = top.path.clone() {
                            self.current_location = Some((path, top.line));
                        }
                        let top_id = top.id;
                        self.load_frame(top_id);
                    }
                    out.push(DapEvent::InspectionUpdated);
                }
                Some("threads") => {
                    self.threads = parse_threads(&msg);
                    if self.pending_pytest_exception_stop.is_none() {
                        out.push(DapEvent::InspectionUpdated);
                    }
                }
                Some("stepInTargets") => {
                    let req_seq = msg.get("request_seq").and_then(Value::as_i64);
                    if let Some((want_seq, inspection)) = self.step_in_targets_pending
                        && req_seq == Some(want_seq)
                    {
                        self.step_in_targets_pending = None;
                        if self.matches_step_in_inspection(inspection) {
                            out.push(DapEvent::StepInTargets {
                                targets: parse_step_in_targets(&msg),
                                inspection,
                            });
                        }
                    }
                }
                Some("gotoTargets") => {
                    let req_seq = msg.get("request_seq").and_then(Value::as_i64);
                    if let Some((want_seq, line)) = self.goto_targets_pending
                        && req_seq == Some(want_seq)
                    {
                        self.goto_targets_pending = None;
                        if !msg["success"].as_bool().unwrap_or(false)
                            || !msg
                                .pointer("/body/targets/0/id")
                                .and_then(Value::as_i64)
                                .is_some_and(|target| self.send_goto_target(target, line))
                        {
                            out.push(DapEvent::GotoRejected { line });
                        }
                    }
                }
                Some("goto") => {
                    let req_seq = msg.get("request_seq").and_then(Value::as_i64);
                    if let GotoState::AwaitingResponse {
                        seq: want_seq,
                        line,
                    } = self.goto_state
                        && req_seq == Some(want_seq)
                    {
                        if msg["success"] == true {
                            self.goto_state = GotoState::AwaitingStop;
                        } else {
                            self.goto_state = GotoState::Idle;
                            out.push(DapEvent::GotoRejected { line });
                        }
                    }
                }
                Some("exceptionInfo") => {
                    let req_seq = msg.get("request_seq").and_then(Value::as_i64);
                    if req_seq.is_some() && req_seq == self.exception_info_seq {
                        self.exception_info_seq = None;
                        let summary = exception_summary(&msg);
                        let exception_id = msg
                            .pointer("/body/exceptionId")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        if let Some(pending) = self.pending_pytest_exception_stop.as_mut() {
                            pending.exception_summary = summary;
                            pending.exception_id = exception_id;
                            pending.exception_info_done = true;
                            self.resolve_pending_pytest_exception_stop(out);
                            return;
                        }
                        if let Some(summary) = summary {
                            out.push(DapEvent::ExceptionInfo { summary });
                        }
                    }
                }
                Some("scopes") => {
                    let seq = msg.get("request_seq").and_then(Value::as_i64);
                    if seq.is_none() || seq != self.pending_scopes {
                        return;
                    }
                    self.pending_scopes = None;
                    self.scopes = parse_scopes(&msg);
                    // An expensive scope (a whole Global object) waits until
                    // the user opens it (#1421), or every step would wait
                    // for it.
                    let refs: Vec<i64> = (0..self.scopes.len())
                        .filter(|&i| self.scope_open(i))
                        .map(|i| self.scopes[i].variables_ref)
                        .collect();
                    for r in refs {
                        self.request_variables(r);
                    }
                    out.push(DapEvent::InspectionUpdated);
                }
                Some("variables") => {
                    let req_seq = msg.get("request_seq").and_then(Value::as_i64);
                    if let Some(reference) = req_seq.and_then(|s| self.pending_var_refs.remove(&s))
                    {
                        self.variables.insert(reference, parse_variables(&msg));
                        out.push(DapEvent::InspectionUpdated);
                    }
                }
                Some("completions") => {
                    if let Some(request_seq) = msg.get("request_seq").and_then(Value::as_i64)
                        && self.pending_completion == Some(request_seq)
                    {
                        self.pending_completion = None;
                        out.push(DapEvent::Completions {
                            request_seq,
                            items: parse_completions(&msg, self.zero_based_completions),
                        });
                    }
                }
                Some("evaluate") => {
                    let req_seq = msg.get("request_seq").and_then(Value::as_i64);
                    if let Some((context, expression, inspection)) =
                        req_seq.and_then(|s| self.pending_evals.remove(&s))
                    {
                        let success = msg.get("success").and_then(Value::as_bool).unwrap_or(false);
                        let result = parse_evaluate_result(&msg).unwrap_or_else(|| {
                            msg.get("message")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string()
                        });
                        // The result text is still useful when a console
                        // command finishes after stepping. Its handle is not.
                        let variables_ref = if success
                            && self.selected_frame.is_some()
                            && inspection == self.inspection
                        {
                            parse_evaluate_variables_ref(&msg)
                        } else {
                            0
                        };
                        out.push(DapEvent::Evaluated {
                            context,
                            expression,
                            result,
                            success,
                            variables_ref,
                        });
                    }
                }
                Some("setVariable" | "setExpression") => {
                    let Some(target) = msg
                        .get("request_seq")
                        .and_then(Value::as_i64)
                        .and_then(|seq| self.pending_sets.remove(&seq))
                    else {
                        return;
                    };
                    let name = target.name;
                    let success = msg.get("success").and_then(Value::as_bool).unwrap_or(false);
                    let value = msg
                        .pointer("/body/value")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    if success
                        && let Some(row) = self
                            .variables
                            .get_mut(&target.parent_ref)
                            .and_then(|vars| vars.iter_mut().find(|v| v.name == name))
                    {
                        row.value.clone_from(&value);
                        if let Some(t) = msg.pointer("/body/type").and_then(Value::as_str) {
                            row.type_name = t.into();
                        }
                        if let Some(r) = msg
                            .pointer("/body/variablesReference")
                            .and_then(Value::as_i64)
                        {
                            row.variables_ref = r;
                        }
                    }
                    let error = (!success).then(|| {
                        msg.get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("adapter rejected new value")
                            .to_string()
                    });
                    out.push(DapEvent::VariableSet { name, value, error });
                }
                // js-debug reports breakpoints `verified:false` ("provisional")
                // before binding them on the fly, so treating its reports as
                // unverified would wrongly render every js/ts breakpoint hollow.
                // Only stdio adapters' reports drive the hollow rendering; for a
                // js-debug session the guard fails and the arm falls through to
                // the no-op `_` below.
                Some("initialize") => {
                    if let Some(body) = msg.get("body") {
                        self.capabilities = body.clone();
                        // Keep only the filters this adapter knows (#1426),
                        // plus those it turns on by default.
                        if let Some(offered) = offered_exception_filters(body) {
                            let mut keep: Vec<String> = self
                                .exception_filters
                                .iter()
                                .filter(|f| offered.iter().any(|(id, _)| id == *f))
                                .cloned()
                                .collect();
                            for (id, default) in &offered {
                                if *default && !keep.contains(id) {
                                    keep.push(id.clone());
                                }
                            }
                            // A toggle made before this reply, in this
                            // adapter's own ids.
                            if self.pending_raised == Some(true) {
                                for id in raised_filter_ids(&offered).unwrap_or_default() {
                                    if !keep.contains(&id) {
                                        keep.push(id);
                                    }
                                }
                            }
                            self.exception_filters = keep;
                        }
                        self.pending_raised = None;
                    }
                }
                Some("launch" | "attach")
                    if msg.get("success").and_then(Value::as_bool) == Some(false) =>
                {
                    let reason = launch_failure_reason(&msg);
                    out.push(DapEvent::Output {
                        category: String::from("stderr"),
                        text: format!("{reason}\n"),
                    });
                    self.launch_error = Some(reason);
                    self.phase = SessionPhase::Terminated;
                    self.current_location = None;
                    self.goto_state = GotoState::Idle;
                    out.push(DapEvent::Terminated);
                }
                Some("dataBreakpointInfo") => {
                    let req_seq = msg.get("request_seq").and_then(Value::as_i64);
                    if let Some(label) = req_seq.and_then(|s| self.pending_data_info.remove(&s)) {
                        let body = msg.get("body");
                        match body.and_then(|b| b.get("dataId")).and_then(Value::as_str) {
                            Some(id) => {
                                self.data_breakpoints.push((id.to_string(), label));
                                self.push_data_breakpoints();
                            }
                            None => {
                                let why = body
                                    .and_then(|b| b.get("description"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("the adapter cannot watch it")
                                    .to_string();
                                out.push(DapEvent::Output {
                                    category: String::from("console"),
                                    text: format!("Cannot break when {label} changes: {why}\n"),
                                });
                            }
                        }
                    }
                }
                Some("setBreakpoints") if self.js_server.is_none() => {
                    let reports = breakpoint_reports(&msg);
                    if self.apply_breakpoint_reports(&reports) {
                        out.push(DapEvent::BreakpointsUpdated);
                    }
                }
                _ => {}
            }
            return;
        }
        // `thread` events announce thread ids; remember the latest so we can
        // target `pause` while the program is running.
        if msg.get("event").and_then(Value::as_str) == Some("thread") {
            if let Some(tid) = msg
                .get("body")
                .and_then(|b| b.get("threadId"))
                .and_then(Value::as_i64)
            {
                self.known_thread = Some(tid);
            }
            return;
        }
        // `breakpoint` events carry late-resolved verification updates.
        if msg.get("event").and_then(Value::as_str) == Some("breakpoint") {
            if self.js_server.is_none() {
                let reports = breakpoint_reports(&msg);
                if update_breakpoint_lines(&mut self.unverified_breakpoints, &reports) {
                    out.push(DapEvent::BreakpointsUpdated);
                }
            }
            return;
        }
        let Some(event) = classify_event(&msg) else {
            return;
        };
        // lldb-dap can send "initialized" after rejecting a terminal
        // launch. Sending configurationDone at that point revives a failed
        // launch as Running and hides the adapter's error (#1032).
        if self.launch_error.is_some() && matches!(event, DapEvent::Initialized) {
            return;
        }
        match &event {
            DapEvent::Initialized => {
                // Push breakpoints + configurationDone to the connection that
                // just initialized (parent or child). `active()` already resolves
                // to the child once it exists, and to the parent before that.
                // A `noDebug` session skips every breakpoint request (#1404).
                if !self.no_debug {
                    self.push_breakpoints();
                    let t = self.active();
                    let _ = t.send(set_exception_breakpoints_request(&self.exception_filters));
                }
                let _ = self.active().send(configuration_done_request());
                self.phase = SessionPhase::Running;
            }
            DapEvent::Stopped { thread_id, reason } => {
                self.goto_state = GotoState::Idle;
                // Run to Cursor's breakpoint lives for one stop, whichever
                // breakpoint or step produced it.
                if let Some((path, _)) = self.run_to.take() {
                    let own = self.breakpoints.get(&path).cloned().unwrap_or_default();
                    let _ = self.active().send(set_breakpoints_request(&path, &own));
                }
                self.pending_pytest_exception_stop = None;
                self.stopped_thread = Some(*thread_id);
                self.known_thread = Some(*thread_id);
                self.phase = SessionPhase::Stopped;

                self.clear_inspection();
                let stack_trace_seq = self.active().send(stack_trace_request(*thread_id)).ok();
                let _ = self.active().send(threads_request());
                // "Paused (exception)" alone does not say what was thrown
                // (#864); the answer arrives as `ExceptionInfo`, for this
                // stop only.
                self.exception_info_seq = None;
                if reason == "exception" && self.supports("supportsExceptionInfoRequest") {
                    self.exception_info_seq = self
                        .active()
                        .send(thread_request("exceptionInfo", *thread_id))
                        .ok();
                }
                // #1397: in pytest test-debug runs, hold an exception stop
                // briefly until `stackTrace` and `exceptionInfo` reply so a
                // trailing `SystemExit` inside pytest's own entry point is
                // auto-continued without flashing a pause in the UI.
                if self.skip_pytest_system_exit && reason == "exception" {
                    let hint = [
                        msg.pointer("/body/description").and_then(Value::as_str),
                        msg.pointer("/body/text").and_then(Value::as_str),
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ");
                    self.pending_pytest_exception_stop = Some(PendingPytestExceptionStop {
                        thread_id: *thread_id,
                        stopped_hint: hint,
                        stack_trace_seq,
                        stack_received: stack_trace_seq.is_none(),
                        exception_info_done: self.exception_info_seq.is_none(),
                        exception_summary: None,
                        exception_id: None,
                    });
                    self.resolve_pending_pytest_exception_stop(out);
                    return;
                }
            }
            DapEvent::Continued => {
                self.phase = SessionPhase::Running;
                self.current_location = None;
                self.exception_info_seq = None;
                self.goto_state = GotoState::Idle;

                self.pending_pytest_exception_stop = None;
                self.clear_inspection();
            }
            DapEvent::Terminated => {
                // A js-debug parent ("bootstrap") can end its own connection
                // while the child debuggee is still running; that must NOT tear
                // the session down. Only the child's exit (or a stdio adapter /
                // parent with no child) actually ends the run.
                if from_child || self.child.is_none() {
                    self.phase = SessionPhase::Terminated;
                    self.current_location = None;
                    self.exception_info_seq = None;
                    self.goto_state = GotoState::Idle;

                    self.pending_pytest_exception_stop = None;
                    self.clear_inspection();
                }
            }
            DapEvent::Output { .. } => {}
            DapEvent::BreakpointsUpdated
            | DapEvent::InspectionUpdated
            | DapEvent::Completions { .. }
            | DapEvent::Evaluated { .. }
            | DapEvent::ExceptionInfo { .. }
            | DapEvent::StepInTargets { .. }
            | DapEvent::RunInTerminal(_)
            | DapEvent::GotoRejected { .. }
            | DapEvent::VariableSet { .. } => {}
        }
        // Suppress the parent's own `terminated` for js-debug while a child is
        // still live (the parent can wind down its bootstrap connection first).
        if from_child || !matches!(event, DapEvent::Terminated) || self.child.is_none() {
            out.push(event);
        }
    }

    /// Whether the adapter declared capability `name` (#611). An adapter
    /// that has not answered `initialize` yet counts as supporting it, so a
    /// request made during startup is sent rather than refused.
    pub fn supports(&self, name: &str) -> bool {
        match &self.capabilities {
            Value::Null => true,
            caps => caps.get(name).and_then(Value::as_bool).unwrap_or(false),
        }
    }

    /// Settle a held pytest exception stop once both `stackTrace` and
    /// `exceptionInfo` (when supported) have arrived (#1397).
    fn resolve_pending_pytest_exception_stop(&mut self, out: &mut Vec<DapEvent>) {
        let ready = self
            .pending_pytest_exception_stop
            .as_ref()
            .is_some_and(|p| p.stack_received && p.exception_info_done);
        if !ready {
            return;
        }
        let pending = self
            .pending_pytest_exception_stop
            .take()
            .expect("checked above");
        if is_pytest_system_exit_stop(
            &self.stack_frames,
            pending.exception_id.as_deref(),
            pending.exception_summary.as_deref(),
            &pending.stopped_hint,
        ) {
            self.phase = SessionPhase::Running;
            self.stopped_thread = None;
            self.current_location = None;
            self.clear_inspection();
            let _ = self
                .active()
                .send(thread_request("continue", pending.thread_id));
            return;
        }
        if let Some(top) = self.stack_frames.first() {
            if let Some(path) = top.path.clone() {
                self.current_location = Some((path, top.line));
            }
            let top_id = top.id;
            self.load_frame(top_id);
        }
        out.push(DapEvent::Stopped {
            thread_id: pending.thread_id,
            reason: String::from("exception"),
        });
        out.push(DapEvent::InspectionUpdated);
        if let Some(summary) = pending.exception_summary {
            out.push(DapEvent::ExceptionInfo { summary });
        }
    }
}

/// True when an exception stop in a pytest test-debug session is pytest's own
/// exit `SystemExit` raised from `pytest/__main__.py` (or `runpy.py` /
/// `_pytest/config/__init__.py`) rather than an exception inside user test code
/// (#1397).
fn is_pytest_system_exit_stop(
    frames: &[StackFrame],
    exception_id: Option<&str>,
    summary: Option<&str>,
    stopped_hint: &str,
) -> bool {
    let is_system_exit = exception_id
        .map(|id| id.split("(note:").next().unwrap_or(id).trim())
        .is_some_and(|id| id == "SystemExit" || id.ends_with(".SystemExit"))
        || summary.is_some_and(|s| {
            s == "SystemExit"
                || s.starts_with("SystemExit:")
                || s.starts_with("builtins.SystemExit")
        })
        || stopped_hint.contains("SystemExit");
    if !is_system_exit {
        return false;
    }
    is_pytest_entry_frame(frames)
}

fn is_pytest_entry_frame(frames: &[StackFrame]) -> bool {
    let Some(top) = frames.first() else {
        return false;
    };
    let is_pytest_file = |f: &StackFrame| {
        f.path.as_deref().is_some_and(|p| {
            let norm = p.to_string_lossy().replace('\\', "/");
            norm.ends_with("/pytest/__main__.py")
                || norm == "pytest/__main__.py"
                || norm.ends_with("/_pytest/config/__init__.py")
        })
    };
    if is_pytest_file(top) {
        return true;
    }
    top.path.as_deref().is_some_and(|p| {
        let norm = p.to_string_lossy().replace('\\', "/");
        norm.ends_with("/runpy.py")
    }) && frames.iter().any(is_pytest_file)
}
