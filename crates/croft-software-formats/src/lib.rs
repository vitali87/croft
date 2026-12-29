//! Document, spreadsheet, archive, media, SVG, inline-image, and utility
//! format engines for `croft-software`.

#[cfg(any(test, feature = "test-hooks"))]
pub use croft_software_core::{alloc_count, test_budget, test_git};
pub use croft_software_core::{
    asciicast, cell_map, collab, color_depth, command_history, command_registry, deep_link,
    default_formatter, diff, editorconfig, ext_proto, file_encoding, file_index, git, glob_list,
    gradient, hot_exit, idle_wait, in_test_harness, io_cap, jobs, jsonc, jsonc_edit, keymap,
    layout_prefs, line_edit, magic, oom, output, packed_lines, paths, permalink, pointer_shape,
    private_file, proc, profiles, program_status, python_env, session, session_host,
    session_record, session_state, shell_integration, snippets, ssh_hosts, startup_gate,
    sticky_notes, tex_text, text_edit, workspace,
};

pub mod agent_lane;
pub mod agents;
pub mod ansi_backend;
pub mod archive;
pub mod clipboard;
pub mod code_lens;
pub mod cpp_build;
pub mod dependencies;
pub mod doc_markdown;
pub mod docx;
pub mod emmet;
pub mod ext_table;
pub mod file_ref;
pub mod fleet;
pub mod gh;
pub mod ghostty;
pub mod gui_path;
pub mod header_source;
pub mod hex;
pub mod history;
pub mod iterm2;
pub mod iterm2_inline;
pub mod live_run;
pub mod macros;
pub mod media;
pub mod mem_relief;
pub mod merge;
pub mod merge_editor;
pub mod notebook_kernel;
pub mod pdf;
pub mod plot;
pub mod port_detect;
pub mod pr_review;
pub mod provenance;
pub mod quick_select;
pub mod quickfix;
pub mod rebase_todo;
pub mod review_ops;
pub mod review_threads;
pub mod rewind;
pub mod sheet;
pub mod sqlite_view;
pub mod startup_trace;
pub mod svg;
pub mod terminal_session;
pub mod tour;
pub mod triggers;
pub mod undo_rebase;
pub mod update_watch;
pub mod user_menu;
pub mod vim;
pub mod word97;

#[cfg(test)]
use croft_software_lang::{highlight, markdown, theme};
