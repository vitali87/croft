#[cfg(all(not(test), not(target_os = "android")))]
#[global_allocator]
static GLOBAL_ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[cfg(test)]
#[global_allocator]
static COUNTING: croft_software_core::alloc_count::Counting =
    croft_software_core::alloc_count::Counting;

#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use croft_software_core::{alloc_count, test_budget, test_git};
#[allow(unused_imports)]
pub(crate) use croft_software_core::{
    asciicast, cell_map, collab, color_depth, command_history, command_registry, deep_link,
    default_formatter, diff, editorconfig, ext_proto, file_encoding, file_index, git, glob_list,
    gradient, hot_exit, idle_wait, io_cap, jobs, jsonc, jsonc_edit, keymap, layout_prefs,
    line_edit, magic, oom, output, packed_lines, paths, permalink, pointer_shape, private_file,
    proc, profiles, program_status, python_env, recent, session, session_host, session_record,
    session_state, shell_integration, snippets, ssh_hosts, startup_gate, sticky_notes, tex_text,
    text_edit, workspace,
};
#[allow(unused_imports)]
pub(crate) use croft_software_formats::{
    agent_lane, agents, ansi_backend, archive, clipboard, code_lens, cpp_build, dependencies, docx,
    emmet, ext_table, file_ref, fleet, gh, ghostty, gui_path, header_source, hex, history, iterm2,
    iterm2_inline, live_run, macros, media, mem_relief, merge, merge_editor, notebook_kernel, pdf,
    plot, port_detect, pr_review, provenance, quick_select, quickfix, rebase_todo, review_ops,
    review_threads, rewind, sheet, sqlite_view, startup_trace, svg, terminal_session, tour,
    triggers, undo_rebase, update_watch, user_menu, vim, word97,
};
#[allow(unused_imports)]
pub(crate) use croft_software_lang::{
    a11y, agent_approval, agent_hook, ansi_text, build_matchers, codeql_ast, codeql_cfg, codeql_db,
    codeql_evallog, codeql_model, codeql_qs, codeql_query, codeql_submit, codeql_variant,
    collab_agent, config_layers, config_sync, dap, ext_host, ext_manifest, ext_payload, ext_tree,
    find, guarded_replace, highlight, http_file, i18n, icons, import_vscode, inline_complete,
    layer_file, log_file, log_view, lsp, markdown, markdown_lint, mcp, net, node, notebook_edit,
    notifications, outline_syntax, pair, pair_host, prefs, prettier, problem_matchers,
    remote_prebuilt, sarif, search, search_editor, settings_editor, settings_table, symbol_range,
    tasks, termux, theme, view_ipc, voice, vscode_extensions, vscode_settings, vscode_theme, web,
    word_suggest, zoxide,
};
#[allow(unused_imports)]
pub(crate) use croft_software_ts_pack::{cold_pager, ts_pack};
#[allow(unused_imports)]
pub(crate) use croft_software_widgets::{notebook, pane_host, testing, widgets};

mod app;
mod build_commit;
mod cli;
mod cloud;
mod codeql_cli;
mod devcontainer;
mod host_colors;
mod install_session;
mod launcher;
mod marketplace;
#[cfg(test)]
mod module_cycles;
mod release_notes;
mod remote;
mod remote_connect;
mod scrubber;
mod session_cli;
mod update_check;
#[cfg(test)]
mod view_boundary;

use anyhow::Result;
use clap::Parser;
use cli::Cli;

fn main() -> Result<()> {
    croft_software_core::mark_real_binary();
    cold_pager::reinstall_after_rust_init();
    startup_trace::init();
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if let Ok(cwd) = std::env::current_dir()
        && let Some(err) = cli::misspelled_subcommand(&args, &cwd)
    {
        err.exit();
    }
    let cli = Cli::parse_from(args);
    let res = cli.run();
    paths::cleanup_session_scratch_dirs();
    res
}

#[cfg(test)]
mod repo_doc_tests {
    /// The release note names the tags by hand, so it can promise one the
    /// table does not carry - it shipped claiming OPTIMIZE, SAFETY and
    /// REVIEW while `COMMENT_KEYWORDS` had seven entries. Tie the prose to
    /// the code: every ALL-CAPS word the note lists must be a real tag.
    #[test]
    fn the_release_note_promises_only_tags_that_exist() {
        let note = include_str!("release_notes/0.1.954.md");
        let promised: Vec<&str> = note
            .split(|c: char| !c.is_ascii_uppercase())
            .filter(|w| w.len() >= 3)
            .collect();
        assert!(
            promised.len() >= 5,
            "the note should name several tags, found {promised:?}"
        );
        for word in promised {
            assert!(
                crate::highlight::COMMENT_KEYWORDS
                    .iter()
                    .any(|(kw, _)| *kw == word),
                "the note promises {word}, which is not a highlighted tag"
            );
        }
    }

    /// Regression guard: the repository's own README draws no false MD012 hits.
    #[test]
    fn repro_readme_has_no_false_md012() {
        let text = include_str!("../README.md");
        let md012: Vec<_> = crate::markdown_lint::lint(text)
            .into_iter()
            .filter(|d| d.message.contains("MD012"))
            .collect();
        assert!(
            md012.is_empty(),
            "false MD012 on the repo README: {md012:?}"
        );
    }
}
