//! Reassemble only consecutive fragments tagged with the caller's marker.
//! Each sender writes one message at a time. A new first part or any
//! malformed part discards the unfinished message.
use anyhow::{Context, Result, ensure};

pub(super) const SENDER: &str = include_str!("messages.js");
const SEQUENCE: &str = "Invalid preview message sequence";
const TOO_LARGE: &str = "Preview message is too large";

#[derive(Default)]
pub(super) struct Message {
    next: usize,
    text: String,
}

impl Message {
    pub(super) fn push(&mut self, line: &str, limit: usize) -> Result<Option<String>> {
        let mut pending = std::mem::take(self);
        if !line.starts_with(['+', '=']) {
            ensure!(line.len() <= limit, TOO_LARGE);
            return Ok(Some(line.to_owned()));
        }
        let last = line.starts_with('=');
        let (index, text) = line[1..].split_once(':').context(SEQUENCE)?;
        let index = index.parse::<usize>().context(SEQUENCE)?;
        if index == 0 {
            ensure!(!last, SEQUENCE);
            pending = Self::default();
        }
        ensure!(index == pending.next && !text.is_empty(), SEQUENCE);
        // Even a 128 KiB report needs fewer than 150 full console parts.
        ensure!(
            index < 256 && pending.text.len() + text.len() <= limit,
            TOO_LARGE
        );
        pending.text.push_str(text);
        if last {
            return Ok(Some(pending.text));
        }
        pending.next += 1;
        *self = pending;
        Ok(None)
    }
}
