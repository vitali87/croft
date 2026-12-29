//! Interactive ratatui UI widgets, test-runner views, notebook controller, and
//! terminal pane host for `croft-software`.

#[cfg(test)]
#[global_allocator]
static COUNTING: croft_software_core::alloc_count::Counting =
    croft_software_core::alloc_count::Counting;

pub use croft_software_core::line_edit;
#[cfg(test)]
pub(crate) use croft_software_core::{alloc_count, test_budget, test_git};
pub(crate) use croft_software_core::{
    cell_map, command_history, command_registry, diff, editorconfig, ext_proto, file_encoding,
    file_index, git, gradient, idle_wait, in_test_harness, jobs, jsonc, magic, output,
    packed_lines, paths, proc, program_status, python_env, recent, session, session_host,
    session_state, shell_integration, snippets, ssh_hosts, startup_gate, text_edit, workspace,
};
pub(crate) use croft_software_formats::{
    agent_lane, agents, ansi_backend, archive, code_lens, dependencies, doc_markdown, docx, emmet,
    ext_table, file_ref, fleet, hex, history, iterm2_inline, live_run, media, merge, merge_editor,
    notebook_kernel, pdf, port_detect, pr_review, provenance, rewind, sheet, sqlite_view, svg,
    triggers, undo_rebase,
};
pub(crate) use croft_software_lang::{
    agent_approval, ansi_text, codeql_ast, codeql_db, codeql_evallog, codeql_model, codeql_query,
    codeql_variant, config_layers, config_sync, dap, ext_manifest, ext_tree, find, guarded_replace,
    highlight, i18n, icons, inline_complete, log_view, lsp, markdown, node, notebook_edit, prefs,
    problem_matchers, sarif, search, settings_editor, settings_table, symbol_range, theme,
    view_ipc, voice, vscode_extensions, zoxide,
};
#[cfg(test)]
pub(crate) use croft_software_lang::{import_vscode, mcp, outline_syntax, vscode_settings};

pub mod notebook;
pub mod pane_host;
pub mod terminal_grid;
pub mod testing;
pub mod widgets;

#[cfg(test)]
mod cross_layer_tests;
