//! Reverse requests for child sessions and local terminal launches.

use super::*;

/// Build the child session-starting request from the configuration
/// vscode-js-debug hands back in its `startDebugging` reverse request. The
/// configuration (carrying the `__pendingTargetId` that ties the child to the
/// right target) is passed through verbatim as the arguments; the command
/// follows the configuration's own `request`, falling back to the reverse
/// request's outer `request` field (the DAP `startDebugging` shape carries it
/// beside the configuration), so an attach session's child attaches rather
/// than launching even when the inner configuration omits the field.
pub fn js_child_launch_request(configuration: &Value, outer_request: Option<&str>) -> Value {
    let command = match configuration
        .get("request")
        .and_then(Value::as_str)
        .or(outer_request)
    {
        Some("attach") => "attach",
        _ => "launch",
    };
    json!({
        "type": "request",
        "command": command,
        "arguments": configuration,
    })
}

/// A recognised `startDebugging` reverse request: vscode-js-debug asks the client
/// to open a child session for `config` and the client must answer the request
/// `request_seq`. `request` is the outer `arguments.request` ("launch" /
/// "attach"), kept separately because the inner configuration may omit its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartDebuggingRequest {
    pub request_seq: i64,
    pub config: Value,
    pub request: Option<String>,
}

/// Recognise a vscode-js-debug `startDebugging` reverse request and pull out the
/// child session configuration + the seq to answer. Returns `None` for anything
/// else (events, responses, other reverse requests like `runInTerminal`). Pure.
pub fn start_debugging_request(msg: &Value) -> Option<StartDebuggingRequest> {
    if msg.get("type")?.as_str()? != "request" {
        return None;
    }
    if msg.get("command")?.as_str()? != "startDebugging" {
        return None;
    }
    let arguments = msg.get("arguments")?;
    Some(StartDebuggingRequest {
        request_seq: msg.get("seq")?.as_i64()?,
        config: arguments.get("configuration")?.clone(),
        request: arguments
            .get("request")
            .and_then(Value::as_str)
            .map(str::to_string),
    })
}

/// Record the working directory when a local launch opts in to terminal
/// execution. Attach requests and the internal Debug Console never opt in.
pub(super) fn terminal_launch_root(request: &Value, cwd: &Path) -> Option<PathBuf> {
    let a = &request["arguments"];
    let interactive = matches!(
        a["console"].as_str(),
        Some("integratedTerminal" | "externalTerminal")
    ) || a["runInTerminal"] == true
        || (a.get("runInTerminal").is_none()
            && matches!(a["terminal"].as_str(), Some("integrated" | "external")));
    (request["command"] == "launch" && interactive).then(|| cwd.to_path_buf())
}

/// A terminal request tied to the adapter connection that sent it (#1032).
/// Both kinds use a Croft PTY. The command is passed as argv, never through
/// a shell string, and a null environment entry removes an inherited value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunInTerminalRequest {
    pub request_seq: i64,
    /// The js-debug child connection that asked, by its number, or `None`
    /// for the adapter itself.
    pub child: Option<u64>,
    pub title: Option<String>,
    pub cwd: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, Option<String>)>,
}

/// Reject malformed requests in full. Dropping individual arguments could
/// change the program being run. Resolve a relative cwd against the launch,
/// even if another workspace or compound member has since gained focus.
pub(super) fn run_in_terminal_request(
    msg: &Value,
    child: Option<u64>,
    root: &Path,
) -> Option<RunInTerminalRequest> {
    if msg["type"] != "request" || msg["command"] != "runInTerminal" {
        return None;
    }
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Arguments {
        kind: Option<String>,
        title: Option<String>,
        #[serde(default)]
        cwd: String,
        args: Vec<String>,
        env: Option<BTreeMap<String, Option<String>>>,
        #[serde(default)]
        args_can_be_interpreted_by_shell: bool,
    }
    let a: Arguments = serde::Deserialize::deserialize(&msg["arguments"]).ok()?;
    let env = a.env.unwrap_or_default();
    if !matches!(a.kind.as_deref(), None | Some("integrated" | "external"))
        || a.args_can_be_interpreted_by_shell
        || a.args.first()?.is_empty()
        || a.args.iter().any(|s| s.contains('\0'))
        || a.cwd.contains('\0')
        || env.iter().any(|(k, v)| {
            k.is_empty() || k.contains(['=', '\0']) || v.as_ref().is_some_and(|s| s.contains('\0'))
        })
    {
        return None;
    }
    Some(RunInTerminalRequest {
        request_seq: msg["seq"].as_i64()?,
        child,
        title: a
            .title
            .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control)),
        cwd: root.join(a.cwd),
        args: a.args,
        env: env.into_iter().collect(),
    })
}

/// Build the DAP response to a `runInTerminal` reverse request (#1032).
/// On `Ok(pid)`, returns `success: true` with `body.processId` when known; on
/// `Err(msg)`, returns `success: false` with the error message so the adapter
/// never stalls waiting.
pub fn run_in_terminal_response(request_seq: i64, result: Result<Option<u32>, &str>) -> Value {
    match result {
        Ok(pid) => {
            let mut body = serde_json::Map::new();
            if let Some(pid) = pid {
                body.insert(String::from("processId"), json!(pid));
            }
            json!({
                "type": "response",
                "request_seq": request_seq,
                "success": true,
                "command": "runInTerminal",
                "body": Value::Object(body),
            })
        }
        Err(msg) => json!({
            "type": "response",
            "request_seq": request_seq,
            "success": false,
            "command": "runInTerminal",
            "message": msg,
        }),
    }
}

/// Build a response to an adapter-initiated reverse request (e.g.
/// `startDebugging`, or any unsupported reverse request). The DAP client MUST
/// answer every reverse request or the adapter blocks waiting; `request_seq`
/// references the adapter's request `seq`.
pub fn reverse_request_response(request_seq: i64, command: &str, success: bool) -> Value {
    json!({
        "type": "response",
        "request_seq": request_seq,
        "success": success,
        "command": command,
        "message": if success { Value::Null } else { Value::from("unsupported by croft") },
    })
}

impl DapSession {
    /// Open the vscode-js-debug child session: connect a second socket to the
    /// same debug server and replay `initialize` + `launch` with the adapter-
    /// provided child configuration (which carries the `__pendingTargetId`).
    pub(super) fn open_child_session(&mut self, config: &Value, outer_request: Option<&str>) {
        let Some((host, port)) = self.js_server.clone() else {
            return;
        };
        // The port was the server's when the parent connected. It must still be
        // for a child to get a terminal.
        let server = self
            .terminal_root
            .as_ref()
            .and(self.transport.proven_server);
        match DapTransport::connect_tcp(&host, port, server) {
            Ok(child) => {
                let mut start = js_child_launch_request(config, outer_request);
                self.child_gets_terminal =
                    start["command"] == "launch" && child.proven_server.is_some();
                let _ = child.send(initialize_request(true, self.child_gets_terminal));
                if self.no_debug && start["command"] == "launch" && start["arguments"].is_object() {
                    start["arguments"]["noDebug"] = json!(true);
                    start["arguments"]["stopOnEntry"] = json!(false);
                }
                let _ = child.send(start);
                self.child = Some(child);
                self.child_number += 1;
            }
            Err(e) => {
                crate::dap::log::log(&format!("js-debug child connect failed: {e}"));
            }
        }
    }

    /// The connection that sent `req`, while it is still open: `None` once a
    /// js-debug child was replaced by the next one, which must not get the
    /// answer to a request it never made.
    fn terminal_origin(&self, req: &RunInTerminalRequest) -> Option<&DapTransport> {
        match req.child {
            None => Some(&self.transport),
            Some(n) if n == self.child_number => self.child.as_ref(),
            Some(_) => None,
        }
    }

    /// Whether the connection that sent `req` still waits for its program.
    pub fn awaits_terminal(&self, req: &RunInTerminalRequest) -> bool {
        self.terminal_origin(req).is_some()
    }

    /// Answer an adapter's `runInTerminal` reverse request on the connection
    /// that sent it (#1032). False when it could not be told.
    pub fn respond_run_in_terminal(
        &self,
        req: &RunInTerminalRequest,
        result: Result<Option<u32>, &str>,
    ) -> bool {
        let resp = run_in_terminal_response(req.request_seq, result);
        self.terminal_origin(req)
            .is_some_and(|connection| connection.send(resp).is_ok())
    }
}
