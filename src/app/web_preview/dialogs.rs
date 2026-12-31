//! Route page questions through Croft's ordinary prompts. Only the view that
//! asked a question can receive the answer, even if a tab was replaced.
use super::*;
use crate::widgets::{
    input_prompt::{InputPrompt, InputPurpose},
    list_picker::{ListPicker, ListPurpose, ListRow},
};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_QUESTION: AtomicU64 = AtomicU64::new(1);

fn label(value: &Value) -> String {
    value
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        .take(256)
        .collect()
}

impl App {
    pub(super) fn offer_page_question(&mut self, tab_id: u64, event: Value) {
        let focused =
            self.web_preview_focused() && self.editor.tab_id == tab_id && !self.popup_open();
        let Some(p) = self.web_previews.iter_mut().find(|p| p.tab_id == tab_id) else {
            return;
        };
        let dialog = event["event"] == "dialog";
        if !focused || p.question.is_some() {
            p.send(if dialog {
                json!({"op":"dialog","accept":false})
            } else {
                json!({"op":"menu","item":null})
            });
            return;
        }
        let id = NEXT_QUESTION.fetch_add(1, Ordering::Relaxed);
        let origin = p.location.origin().ascii_serialization();
        if dialog {
            let title = format!("Page · {origin} · {}", label(&event["message"]));
            let purpose = InputPurpose::WebDialog { id };
            let prompt = if event["kind"] == "prompt" {
                let mut prompt =
                    InputPrompt::new(purpose, title, "").with_value(label(&event["default"]));
                prompt.allow_blank = true;
                prompt
            } else {
                InputPrompt::confirm(purpose, title, "Enter accepts · Esc dismisses")
            };
            p.question = Some(id);
            self.open_input_prompt(prompt);
        } else {
            let mut rows = Vec::new();
            let mut selected = 0;
            for item in event["items"].as_array().into_iter().flatten().take(1024) {
                let Some(choice) = item["id"].as_u64().and_then(|x| u32::try_from(x).ok()) else {
                    continue;
                };
                if item["enabled"] != true {
                    continue;
                }
                if item["selected"] == true {
                    selected = rows.len();
                }
                let group = label(&item["group"]);
                let mut text = label(&item["label"]);
                if !group.is_empty() {
                    text = format!("{group} / {text}");
                }
                rows.push(ListRow {
                    id: choice.to_string(),
                    label: text,
                });
            }
            if rows.is_empty() {
                p.send(json!({"op":"menu","item":null}));
                return;
            }
            p.question = Some(id);
            let mut picker = ListPicker::new(
                ListPurpose::WebMenu { id },
                format!("Page · {origin}"),
                rows,
            );
            picker.selected = selected;
            self.open_list_picker(picker, "No enabled choices");
        }
    }

    fn answer_page(&mut self, id: u64, response: Value) {
        if let Some(p) = self
            .web_previews
            .iter_mut()
            .find(|p| p.question == Some(id))
        {
            p.question = None;
            p.send(response);
        }
    }

    pub(in crate::app) fn answer_page_menu(&mut self, id: u64, item: Option<u32>) {
        self.answer_page(id, json!({"op":"menu","item":item}));
    }

    pub(in crate::app) fn answer_page_dialog(&mut self, id: u64, value: Option<&str>) {
        self.answer_page(
            id,
            json!({"op":"dialog","accept":value.is_some(),"text":value}),
        );
    }
}
