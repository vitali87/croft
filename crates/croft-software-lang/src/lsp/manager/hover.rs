//! Hover, and rust-analyzer's own requests (expand macro, parent module and others).

use super::*;
use crate::idle_wait::SendToUi;

/// The answer to one of rust-analyzer's own requests (#1626), raw; `Err`
/// says why there is none (no rust-analyzer for the file, or its error).
#[derive(Debug)]
pub struct RustAnalyzerResult {
    pub request_id: u64,
    pub request: crate::lsp::rust_analyzer::RaRequest,
    pub outcome: Result<serde_json::Value, String>,
}

#[derive(Debug)]
pub struct HoverResult {
    pub request_id: u64,
    pub text: Option<lsp_types::MarkupContent>,
}

impl LspManager {
    pub fn request_hover(&mut self, path: PathBuf, line: u32, character: u32) -> u64 {
        self.send_request(|request_id| Cmd::RequestHover {
            request_id,
            path,
            line,
            character,
        })
    }

    pub fn drain_hover(&self) -> Option<HoverResult> {
        self.replies.hover.try_recv().ok()
    }

    /// Test hook: deliver a hover reply as if a server had answered.
    #[cfg(any(test, feature = "test-hooks"))]
    pub fn push_hover_for_test(&self, result: HoverResult) {
        self.reply_test_tx
            .hover
            .send(result)
            .expect("hover channel open");
    }

    /// Send one of rust-analyzer's own requests (#1626) for the caret at
    /// UTF-16 `(line, character)` in `path`; the answer arrives on
    /// [`LspManager::drain_rust_analyzer`] under the returned id.
    pub fn request_rust_analyzer(
        &mut self,
        path: PathBuf,
        request: crate::lsp::rust_analyzer::RaRequest,
        line: u32,
        character: u32,
    ) -> u64 {
        let id = self.next_request_id;
        self.next_request_id += 1;
        let _ = self.cmd_tx.send(Cmd::RustAnalyzer {
            request_id: id,
            path,
            request,
            line,
            character,
        });
        id
    }

    pub fn drain_rust_analyzer(&self) -> Option<RustAnalyzerResult> {
        self.replies.rust_analyzer.try_recv().ok()
    }
}

impl WorkerState {
    /// Send `request` to the rust-analyzer serving `path` (#1626). Every
    /// path answers: with no rust-analyzer for the file the reply says so,
    /// so the command that asked never waits on nothing.
    pub(super) async fn request_rust_analyzer(
        &mut self,
        request_id: u64,
        path: PathBuf,
        request: crate::lsp::rust_analyzer::RaRequest,
        (line, character): (u32, u32),
        tx: &std_mpsc::Sender<RustAnalyzerResult>,
    ) {
        let answer = |outcome: Result<serde_json::Value, String>| RustAnalyzerResult {
            request_id,
            request,
            outcome,
        };
        let not_running = || {
            answer(Err(format!(
                "{} is not running for this file",
                crate::lsp::rust_analyzer::SERVER
            )))
        };
        let Some(doc) = self.docs.get(&path) else {
            let _ = tx.send_to_ui(not_running());
            return;
        };
        let key = doc.client_key();
        self.ensure_clients(key.0, &key.1).await;
        let picked = self.clients.get(&key).and_then(|clients| {
            clients
                .iter()
                .find(|c| c.name == crate::lsp::rust_analyzer::SERVER)
                .map(|c| c.client.clone())
        });
        let (Some(client_arc), Ok(uri)) = (picked, Url::from_file_path(&path)) else {
            let _ = tx.send_to_ui(not_running());
            return;
        };
        let params = request.params(&uri, line, character);
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut client = client_arc.lock().await.requests();
            let outcome = client
                .rust_analyzer(request, params)
                .await
                .map_err(|e| format!("{e:#}"));
            if let Err(e) = &outcome {
                log_file::log(&format!(
                    "lsp[rust-analyzer] {} error: {e}",
                    request.method()
                ));
            }
            let _ = tx.send_to_ui(RustAnalyzerResult {
                request_id,
                request,
                outcome,
            });
        });
    }

    pub(super) async fn request_hover(
        &mut self,
        request_id: u64,
        path: PathBuf,
        line: u32,
        character: u32,
        tx: &std_mpsc::Sender<HoverResult>,
    ) {
        // Every hover is answered, an empty answer when no server can give
        // one: the app holds a problem's message until the reply, and Show
        // Hover says when there is nothing (#1518).
        let none = || {
            let _ = tx.send_to_ui(HoverResult {
                request_id,
                text: None,
            });
        };
        let servers = match self.pick_servers(&path, |c| c.supports_hover).await {
            Ok(picked) => picked,
            Err(NoServer::Unsupported | NoServer::Unknown) => return none(),
        };
        let Ok(uri) = Url::from_file_path(&path) else {
            return none();
        };
        let tx = tx.clone();
        let names: Vec<String> = servers.iter().map(|s| s.name.clone()).collect();
        log_file::log(&format!(
            "hover request id={request_id} servers={names:?} path={} line={line} char={character}",
            path.display()
        ));
        tokio::spawn(async move {
            let parts: Vec<lsp_types::MarkupContent> = ask_all(
                servers,
                |server_name, client_arc| {
                    let uri = uri.clone();
                    async move {
                        let mut client = client_arc.lock().await.requests();
                        let resp = client.hover(uri, line, character).await;
                        drop(client);
                        match resp {
                            Ok(Some(h)) => hover_text(&h.contents),
                            Ok(None) => None,
                            Err(e) => {
                                log_file::log(&format!("lsp[{server_name}] hover error: {e}"));
                                None
                            }
                        }
                    }
                },
                |_| false,
            )
            .await
            .into_iter()
            .flatten()
            .collect();
            let text = combine_hover(parts);
            log_file::log(&format!(
                "hover response id={request_id} servers={names:?} has_text={}",
                text.is_some()
            ));
            let _ = tx.send_to_ui(HoverResult { request_id, text });
        });
    }
}

/// Retain a single server's markup. When a second server contributes
/// Markdown, fence literal text so it cannot turn into links or formatting.
fn combine_hover(mut parts: Vec<lsp_types::MarkupContent>) -> Option<lsp_types::MarkupContent> {
    if parts.len() < 2 {
        return parts.pop();
    }
    let markdown = parts.iter().any(|part| part.kind == MarkupKind::Markdown);
    let value = parts
        .into_iter()
        .map(|part| {
            if markdown && part.kind == MarkupKind::PlainText {
                marked_string_text(&MarkedString::LanguageString(lsp_types::LanguageString {
                    language: String::from("text"),
                    value: part.value,
                }))
            } else {
                part.value
            }
        })
        .collect::<Vec<_>>()
        .join("\n\n---\n\n");
    Some(lsp_types::MarkupContent {
        kind: if markdown {
            MarkupKind::Markdown
        } else {
            MarkupKind::PlainText
        },
        value,
    })
}

/// A legacy MarkedString is Markdown, except for the typed form which
/// describes a literal code block. Make its fence longer than any run in
/// the payload so examples containing backticks stay inside the block.
fn marked_string_text(m: &MarkedString) -> String {
    match m {
        MarkedString::String(s) => s.clone(),
        MarkedString::LanguageString(ls) if ls.value.trim().is_empty() => String::new(),
        MarkedString::LanguageString(ls) => {
            let longest = ls
                .value
                .split(|c| c != '`')
                .map(str::len)
                .max()
                .unwrap_or(0);
            let fence = "`".repeat((longest + 1).max(3));
            let tag = ls
                .language
                .split_whitespace()
                .next()
                .unwrap_or("")
                .replace('`', "");
            format!("{fence}{tag}\n{}\n{fence}", ls.value.trim_end_matches('\n'))
        }
    }
}

pub(super) fn hover_text(contents: &HoverContents) -> Option<lsp_types::MarkupContent> {
    let (kind, text) = match contents {
        HoverContents::Scalar(m) => (MarkupKind::Markdown, marked_string_text(m)),
        HoverContents::Markup(mc) => (mc.kind.clone(), mc.value.clone()),
        HoverContents::Array(items) => (
            MarkupKind::Markdown,
            items
                .iter()
                .map(marked_string_text)
                .filter(|s| !s.trim().is_empty())
                .collect::<Vec<_>>()
                .join("\n\n"),
        ),
    };
    let value = text.trim_end().trim_start_matches(['\r', '\n']);
    (!value.trim().is_empty()).then(|| lsp_types::MarkupContent {
        kind,
        value: value.to_string(),
    })
}

/// Hover capability (`boolean | HoverOptions`), same bare-`false` rule.
pub(super) fn hover_supported(cap: &Option<HoverProviderCapability>) -> bool {
    match cap {
        Some(HoverProviderCapability::Simple(b)) => *b,
        Some(HoverProviderCapability::Options(_)) => true,
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::MarkupContent;

    fn plain(text: &str) -> MarkupContent {
        MarkupContent {
            kind: MarkupKind::PlainText,
            value: text.into(),
        }
    }

    #[test]
    fn literal_hovers_remain_plain_text() {
        assert!(combine_hover(Vec::new()).is_none());
        assert_eq!(
            combine_hover(vec![plain("*literal*")]),
            Some(plain("*literal*"))
        );
        assert_eq!(
            combine_hover(vec![plain("a"), plain("**b**")]),
            Some(plain("a\n\n---\n\n**b**"))
        );
    }

    #[test]
    fn mixed_hover_protects_literal_text_and_preserves_server_order() {
        let markdown = MarkupContent {
            kind: MarkupKind::Markdown,
            value: "**docs**".into(),
        };
        let result = combine_hover(vec![plain("*literal* ```"), markdown]).unwrap();
        assert_eq!(result.kind, MarkupKind::Markdown);
        assert_eq!(
            result.value,
            "````text\n*literal* ```\n````\n\n---\n\n**docs**"
        );
    }
}
