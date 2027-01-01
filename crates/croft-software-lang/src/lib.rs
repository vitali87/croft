//! Language intelligence (LSP, DAP, SARIF, CodeQL, tree-sitter highlighting,
//! Markdown, workspace search), preferences, themes, and network helpers for
//! `croft-software`.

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
pub use croft_software_ts_pack::{cold_pager, ts_pack};

pub mod a11y;
pub mod agent_approval;
pub mod agent_hook;
pub mod ansi_text;
pub mod build_matchers;
pub mod codeql_ast;
pub mod codeql_cfg;
pub mod codeql_db;
pub mod codeql_evallog;
pub mod codeql_model;
pub mod codeql_qs;
pub mod codeql_query;
pub mod codeql_submit;
pub mod codeql_variant;
pub mod collab_agent;
pub mod config_layers;
pub mod config_sync;
pub mod dap;
pub mod ext_host;
pub mod ext_manifest;
pub mod ext_payload;
pub mod ext_tree;
pub mod find;
pub mod guarded_replace;
pub mod highlight;
pub mod http_file;
pub mod i18n;
pub mod icons;
pub mod import_vscode;
pub mod inline_complete;
pub mod layer_file;
pub mod log_file;
pub mod log_view;
pub mod lsp;
pub mod markdown;
pub mod markdown_lint;
pub mod mcp;
pub mod net;
pub mod node;
pub mod notebook_edit;
pub mod notifications;
pub mod outline_syntax;
pub mod pair;
pub mod pair_host;
pub mod prefs;
pub mod prettier;
pub mod problem_matchers;
pub mod remote_prebuilt;
pub mod sarif;
pub mod search;
pub mod search_editor;
pub mod settings_editor;
pub mod settings_table;
pub mod symbol_range;
pub mod tasks;
pub mod termux;
pub mod theme;
pub mod view_ipc;
pub mod voice;
pub mod vscode_extensions;
pub mod vscode_settings;
pub mod vscode_theme;
pub mod web;
pub mod word_suggest;
pub mod zoxide;
