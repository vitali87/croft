//! Debug Console completions. DAP columns and replacement ranges use UTF-16
//! code units, while the prompt keeps a character index.

use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub label: String,
    text: String,
    start: Option<usize>,
    zero_based_start: bool,
    length: usize,
    selection_start: Option<usize>,
}

/// The column is one-based, as advertised in `initialize`. A multiline paste
/// can leave the caret on any line.
pub(super) fn completions_request(text: &str, caret: usize, frame: i64) -> Value {
    let prefix = &text[..crate::line_edit::byte_of(text, caret)];
    let line = prefix.bytes().filter(|&c| c == b'\n').count() + 1;
    let column = prefix
        .rsplit('\n')
        .next()
        .unwrap_or_default()
        .encode_utf16()
        .count()
        + 1;
    json!({"type":"request","command":"completions","arguments":{
        "text":text, "line":line, "column":column,"frameId":frame
    }})
}

impl DapSession {
    /// A missing capability or a running debuggee leaves Tab available for
    /// the tree. A new request supersedes any earlier one on the wire.
    pub fn complete_repl(&mut self, text: &str, caret: usize) -> Option<i64> {
        if self.phase != SessionPhase::Stopped
            || self.capabilities.is_null()
            || !self.supports("supportsCompletionsRequest")
        {
            return None;
        }
        let request = completions_request(text, caret, self.selected_frame?);
        self.pending_completion = self.active().send(request).ok();
        self.pending_completion
    }
}

/// Keep the adapter's insertion text separate from its displayed label.
/// `zero_based_start` reflects the adapter's `CompletionItem.start` convention
/// (`true` for adapters like debugpy and vscode-js-debug that always emit
/// zero-based starts; `false` for one-based DAP adapters).
pub(super) fn parse_completions(response: &Value, zero_based_start: bool) -> Vec<Completion> {
    let Some(items) = response
        .pointer("/body/targets")
        .and_then(Value::as_array)
        .filter(|_| response["success"] == true)
    else {
        return Vec::new();
    };
    let mut items: Vec<_> = items
        .iter()
        .filter(|v| v["label"].as_str().is_some_and(|s| !s.is_empty()))
        .collect();
    items.sort_by_key(|item| {
        item["sortText"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| item["label"].as_str())
            .unwrap_or_default()
    });
    items
        .into_iter()
        .take(512)
        .map(|item| {
            let num = |key: &str| item[key].as_u64().and_then(|n| usize::try_from(n).ok());
            let label = item["label"].as_str().unwrap_or_default();
            let text = item["text"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or(label);
            Completion {
                label: label.replace(['\r', '\n', '\t'], " "),
                text: crate::text_edit::normalize_newlines(text),
                start: num("start"),
                zero_based_start,
                length: num("length").unwrap_or(0),
                selection_start: num("selectionStart"),
            }
        })
        .collect()
}

/// Convert an exact UTF-16 boundary. A broken adapter range must never delete
/// a different part of the input or split a surrogate pair.
fn byte_at(text: &str, units: usize) -> Option<usize> {
    let mut remaining = units;
    for (at, c) in text.char_indices() {
        if remaining == 0 {
            return Some(at);
        }
        remaining = remaining.checked_sub(c.len_utf16())?;
    }
    (remaining == 0).then_some(text.len())
}

impl Completion {
    /// Apply only the adapter's edit to the active line, preserving the
    /// expression around the replacement span. When `start` is omitted,
    /// `length` overwrites the typed prefix ending at the caret (as lldb-dap
    /// sends); otherwise `zero_based_start` selects zero- vs one-based indexing
    /// independently of where the replacement ends.
    pub fn apply(&self, text: &str, caret: usize) -> Option<(String, usize)> {
        let at = crate::line_edit::byte_of(text, caret);
        let base = text[..at].rfind('\n').map_or(0, |i| i + 1);
        let line = text[base..].split('\n').next()?;
        let offset = text[base..at].encode_utf16().count();
        let (start, end) = match self.start {
            None => (offset.saturating_sub(self.length), offset),
            Some(s) if self.zero_based_start => (s, s.checked_add(self.length)?),
            Some(0) => (0, self.length),
            Some(s) => {
                let start = s - 1;
                (start, start.checked_add(self.length)?)
            }
        };
        let start_byte = base + byte_at(line, start)?;
        let end_byte = base + byte_at(line, end)?;
        let cursor = self
            .selection_start
            .and_then(|u| byte_at(&self.text, u))
            .unwrap_or(self.text.len());
        let new_caret = text[..start_byte].chars().count() + self.text[..cursor].chars().count();
        let mut result = text.to_string();
        result.replace_range(start_byte..end_byte, &self.text);
        Some((result, new_caret))
    }
}
