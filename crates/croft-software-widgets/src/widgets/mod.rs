pub mod agent_lane;
pub mod approval_popup;
pub mod branch_picker;
pub mod captures;
pub mod codeql;
pub mod command_palette;
pub mod commit_graph;
pub mod completion_popup;
pub mod confirm_frame;
pub mod connect_dialog;
pub mod dependencies;
pub mod diff;
pub mod diff_syntax;
pub mod drawn_rows;
pub mod editor;
pub mod editor_find;
pub mod extensions;
pub mod file_finder;
pub mod file_tree;
pub mod fleet;
pub mod header_pill;
pub mod history_popup;
pub mod hover;
pub mod hover_popup;
pub mod input_prompt;
pub use crate::line_edit;
pub mod list_picker;
pub mod message_card;
pub mod open_editors;
pub mod osk;
pub mod outline;
pub mod output;
pub mod picker_colours;
pub mod picker_query;
pub mod picker_rows;
mod popup_docs;
pub mod ports;
pub mod pr_review;
pub mod problems;
pub mod process_picker;
pub mod quick_input;
pub mod remote;
pub mod run_debug;
pub mod scm_menu;
pub mod scrollbar;
pub mod search;
pub mod settings_editor;
pub mod shortcuts;
pub mod signature_help_popup;
pub mod source_control;
pub mod surface;
pub mod symbol_picker;
pub mod terminal;
pub mod testing;
pub mod timeline;
pub mod update_popup;
pub mod view_cx;
pub mod workspace_symbols;
pub mod zoxide_jump;

#[cfg(test)]
mod overflow_tests;

#[cfg(test)]
mod tests {
    #[test]
    fn line_edit_word_flags_classify_as_the_editor_does() {
        let t = "e\u{301}x \u{301}y-\u{FE0F}_z";
        let chars: Vec<char> = t.chars().collect();
        let want: Vec<bool> = (0..chars.len())
            .map(|i| crate::widgets::editor::word_char_at(&chars, i))
            .collect();
        assert_eq!(crate::line_edit::word_flags(t), want);
    }
}
