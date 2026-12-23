//! One-shot import of a VS Code user profile (#351): settings, keybindings
//! and snippets.
//!
//! Most of what a VS Code user misses on day one is their own configuration,
//! and croft already reads VS Code's formats in several places (the
//! `.vscode/settings.json` subset, `launch.json`, `tasks.json`,
//! `.code-workspace`). This finishes the job for the USER-level files.
//!
//! # Three conversions of very different difficulty
//!
//! **Snippets** are nearly free: croft's `snippets.json` already mirrors
//! VS Code's global snippets file, tab-stop syntax included. The only real
//! work is that VS Code splits them per language by FILENAME
//! (`snippets/python.json`), which croft carries as a `scope` field.
//!
//! **Keybindings** share a file shape and disagree on every command id, so
//! they convert through a table. An unmapped id is dropped and named, never
//! guessed at: a chord silently bound to the wrong action is worse than one
//! that did not come across.
//!
//! **Settings** is where the two editors genuinely differ. Only keys croft has
//! a real equivalent of are mapped; everything else is listed as unmapped
//! rather than dropped silently, because "my settings imported" and "my
//! settings are gone" must not look the same.
//!
//! # Merge, never overwrite
//!
//! An existing croft value always wins, and the conflict is reported. Import
//! is therefore idempotent: running it twice changes nothing the second time.
//! Someone who has already tuned croft must not lose that by curiosity.

use anyhow::{Context, Result};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A VS Code-family user directory, by product name. Cursor and VSCodium are
/// the same format under a different folder, and someone arriving from one of
/// them is exactly the user this exists for.
const USER_DIRS: &[(&str, &str)] = &[
    ("VS Code", "Code"),
    ("VS Code Insiders", "Code - Insiders"),
    ("VSCodium", "VSCodium"),
    ("Cursor", "Cursor"),
    ("Windsurf", "Windsurf"),
];

/// Candidate user directories that exist on this machine, most standard first.
pub fn discover_profiles() -> Vec<(String, PathBuf)> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        // macOS keeps them under Application Support; Linux under the XDG
        // config dir. Probing both is cheaper than deciding by target_os and
        // works when a home directory is shared between them.
        roots.push(home.join("Library").join("Application Support"));
        roots.push(home.join(".config"));
    }
    if let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) {
        roots.push(appdata);
    }
    let mut found = Vec::new();
    for (label, dir) in USER_DIRS {
        for root in &roots {
            let candidate = root.join(dir).join("User");
            if candidate.is_dir()
                && !found
                    .iter()
                    .any(|(_, p): &(String, PathBuf)| p == &candidate)
            {
                found.push(((*label).to_string(), candidate));
            }
        }
    }
    found
}

/// The user directory a `--from` path names (#916): the path itself, or its
/// `User` folder when the path is the product folder one level up
/// (`~/.config/Code`), which holds none of a profile's files itself. Read
/// as given, that folder imported nothing and said only "0 settings, 0
/// keybindings".
pub fn user_dir_in(dir: &Path) -> PathBuf {
    let holds_a_profile = |d: &Path| {
        ["settings.json", "keybindings.json", "snippets"]
            .iter()
            .any(|f| d.join(f).exists())
    };
    let user = dir.join("User");
    if !holds_a_profile(dir) && holds_a_profile(&user) {
        user
    } else {
        dir.to_path_buf()
    }
}

/// One VS Code settings key croft understands, and how it lands.
struct SettingMap {
    vscode: &'static str,
    /// Croft pref key, or `None` when the source key sets more than one.
    croft: &'static str,
    convert: fn(&Value) -> Option<Value>,
}

fn as_bool(v: &Value) -> Option<Value> {
    v.as_bool().map(Value::from)
}

fn negated(v: &Value) -> Option<Value> {
    v.as_bool().map(|b| Value::from(!b))
}

/// VS Code writes this one as a bool OR as `"on"` / `"off"` / `"auto"`
/// depending on the setting's age.
fn off_means_disabled(v: &Value) -> Option<Value> {
    match v {
        Value::Bool(b) => Some(Value::from(!*b)),
        Value::String(s) => Some(Value::from(s == "off")),
        _ => None,
    }
}

fn never_means_disabled(v: &Value) -> Option<Value> {
    v.as_str().map(|s| Value::from(s == "never"))
}

fn none_means_disabled(v: &Value) -> Option<Value> {
    v.as_str().map(|s| Value::from(s == "none"))
}

fn as_word_suggestions(v: &Value) -> Option<Value> {
    // VS Code took a boolean before 1.84 (`true` was matching documents) and
    // takes one of four ids since; croft keeps the ids.
    let mapped = match v {
        Value::Bool(true) => "matchingDocuments",
        Value::Bool(false) => "off",
        Value::String(s) => match s.as_str() {
            "off" | "currentDocument" | "matchingDocuments" | "allDocuments" => s.as_str(),
            _ => return None,
        },
        _ => return None,
    };
    Some(Value::String(mapped.to_string()))
}

fn as_whitespace_mode(v: &Value) -> Option<Value> {
    // VS Code has five whitespace modes; croft has three (WhitespaceMode:
    // none, selection, all). Only ids croft can actually represent are
    // emitted.
    //
    // An earlier version mapped `selection` and `trailing` onto "boundary",
    // which croft has NO variant for. `selection` still behaved correctly by
    // ACCIDENT: `WhitespaceMode::from_pref` sends anything unrecognised to
    // Selection, so a wrong id landed on the right mode and would have broken
    // the moment that fallback changed.
    let s = v.as_str()?;
    let mapped = match s {
        "none" | "selection" | "all" => s,
        // Neither has a croft mode: `boundary` marks whitespace BETWEEN words
        // and `trailing` only at line ends, so rendering either as `all`
        // would mark whitespace the user deliberately kept. The honest
        // nearest is none, and the caller reports the loss.
        "boundary" | "trailing" => "none",
        _ => return None,
    };
    Some(Value::from(mapped))
}

/// VS Code's `editor.rulers` (#1524): each ruler is a column number or an
/// object with a `column` (and a `color` croft does not carry). An entry
/// that is neither, or not a usable column, is left out.
fn as_rulers(v: &Value) -> Option<Value> {
    let columns: Vec<u16> = v
        .as_array()?
        .iter()
        .filter_map(|r| r.as_u64().or_else(|| r.get("column")?.as_u64()))
        .filter_map(|c| u16::try_from(c).ok())
        .filter(|&c| c > 0)
        .collect();
    Some(Value::from(columns))
}

/// `editor.lineNumbers` (#1576): VS Code's four modes are croft's.
fn as_line_numbers(v: &Value) -> Option<Value> {
    v.as_str()
        .filter(|s| matches!(*s, "on" | "off" | "relative" | "interval"))
        .map(Value::from)
}

fn as_scrollback(v: &Value) -> Option<Value> {
    v.as_u64().map(Value::from)
}

/// `editor.tabSize` (#1553): positive tab width (1..=16); 0 or non-integers
/// are rejected rather than imported as an unusable width.
fn as_tab_size(v: &Value) -> Option<Value> {
    v.as_u64()
        .filter(|&n| (1..=16).contains(&n))
        .map(Value::from)
}

/// VS Code's `files.exclude` / `search.exclude` object (#1345): the globs
/// set to `true`. A `when` clause hides a file only next to a sibling croft
/// does not look for, so it is left out: a dropped entry shows a file, a
/// misread one would hide it.
///
/// VS Code matches these globs against the workspace-relative path, so a
/// bare `build` is the root's `build` only, where croft's own bare glob
/// matches at any depth and hid `scripts/build/` too (#1479). Such a glob
/// crosses anchored, as `/build`. A glob that already starts with `/`
/// matches no workspace-relative path in VS Code, so it is left out rather
/// than read as croft's root anchor, which would hide a file VS Code shows.
///
/// A glob set to `false` takes back the same glob from a lower layer, as in
/// VS Code, so it crosses as `!glob` (#1494). A glob that itself starts
/// with `!` is a literal one in VS Code, so it crosses escaped, as `\!glob`.
fn as_enabled_globs(v: &Value) -> Option<Value> {
    let obj = v.as_object()?;
    Some(Value::from(
        obj.iter()
            .filter(|(glob, on)| on.as_bool().is_some() && !glob.starts_with('/'))
            .map(|(glob, on)| {
                let glob = if glob.starts_with('!') && glob.contains('/') {
                    format!("\\{glob}")
                } else if glob.contains('/') || glob.starts_with("**") {
                    glob.clone()
                } else {
                    format!("/{glob}")
                };
                if on.as_bool() == Some(true) {
                    glob
                } else {
                    format!("!{glob}")
                }
            })
            .collect::<Vec<String>>(),
    ))
}

/// A non-empty string, or an explicit `null`, which VS Code accepts for
/// `editor.defaultFormatter` to clear one named in a lower layer.
fn as_string(v: &Value) -> Option<Value> {
    if v.is_null() {
        return Some(Value::Null);
    }
    v.as_str().filter(|s| !s.is_empty()).map(Value::from)
}

/// VS Code's `files.associations` object (#1574): each glob with the
/// language id it names, kept where croft can highlight or serve that
/// language (or it is `plaintext`). An entry naming a language croft has
/// neither is left out, so the file keeps the language croft picks for it.
fn as_associations(v: &Value) -> Option<Value> {
    let obj = v.as_object()?;
    let kept: Map<String, Value> = obj
        .iter()
        .filter_map(|(glob, id)| {
            let id = crate::highlight::normalised_language_id(id.as_str()?);
            crate::highlight::known_language_id(&id).then(|| (glob.clone(), Value::from(id)))
        })
        .collect();
    (!kept.is_empty()).then_some(Value::Object(kept))
}

/// The `files.associations` entries [`as_associations`] leaves out, one
/// report line each, so the import lists every language croft lacks.
fn rejected_associations(v: &Value) -> Vec<String> {
    let Some(obj) = v.as_object() else {
        return Vec::new();
    };
    obj.iter()
        .filter(|(_, id)| {
            id.as_str().is_none_or(|id| {
                !crate::highlight::known_language_id(&crate::highlight::normalised_language_id(id))
            })
        })
        .map(|(glob, id)| format!("files.associations {glob} (croft has no language {id})"))
        .collect()
}

/// `files.encoding` (#1432), kept as written when croft can decode it, so
/// an id croft has no encoding for is reported rather than imported.
fn as_encoding(v: &Value) -> Option<Value> {
    let id = v.as_str()?;
    crate::file_encoding::parse(id).map(|_| Value::from(id))
}

/// The croft settings a VS Code `settings.json` key maps to, for telling a
/// user who wrote the VS Code name in croft's config which keys to use
/// (#1607). `files.autoSave` sets two: its focus and window modes are
/// `auto_save_on_focus_change`, not a delayed `auto_save`.
pub fn croft_keys_for(vscode_key: &str) -> Option<&'static [&'static str]> {
    match vscode_key {
        "files.autoSave" => Some(&["auto_save", "auto_save_on_focus_change"]),
        "workbench.colorTheme" => Some(&["theme"]),
        _ => SETTINGS
            .iter()
            .find(|m| m.vscode == vscode_key)
            .map(|m| std::slice::from_ref(&m.croft)),
    }
}

const SETTINGS: &[SettingMap] = &[
    SettingMap {
        vscode: "json.schemas",
        croft: "json_schemas",
        convert: |v| v.is_array().then(|| v.clone()),
    },
    SettingMap {
        vscode: "yaml.schemas",
        croft: "yaml_schemas",
        convert: |v| v.is_object().then(|| v.clone()),
    },
    SettingMap {
        vscode: "editor.formatOnSave",
        croft: "format_on_save",
        convert: as_bool,
    },
    SettingMap {
        vscode: "editor.codeActionsOnSave",
        croft: "code_actions_on_save",
        convert: |v| v.is_object().then(|| v.clone()),
    },
    SettingMap {
        vscode: "editor.defaultFormatter",
        croft: "default_formatter",
        convert: as_string,
    },
    SettingMap {
        vscode: "editor.tabSize",
        croft: "tab_size",
        convert: as_tab_size,
    },
    SettingMap {
        vscode: "editor.insertSpaces",
        croft: "insert_spaces",
        convert: as_bool,
    },
    SettingMap {
        vscode: "editor.detectIndentation",
        croft: "detect_indentation",
        convert: as_bool,
    },
    SettingMap {
        vscode: "files.insertFinalNewline",
        croft: "insert_final_newline",
        convert: as_bool,
    },
    SettingMap {
        vscode: "files.trimTrailingWhitespace",
        croft: "trim_trailing_whitespace",
        convert: as_bool,
    },
    SettingMap {
        vscode: "files.trimFinalNewlines",
        croft: "trim_final_newlines",
        convert: as_bool,
    },
    SettingMap {
        vscode: "editor.formatOnType",
        croft: "format_on_type",
        convert: as_bool,
    },
    SettingMap {
        vscode: "editor.bracketPairColorization.enabled",
        croft: "disable_bracket_colors",
        convert: negated,
    },
    SettingMap {
        vscode: "editor.guides.indentation",
        croft: "disable_indent_guides",
        convert: negated,
    },
    SettingMap {
        vscode: "editor.lineNumbers",
        croft: "line_numbers",
        convert: as_line_numbers,
    },
    SettingMap {
        vscode: "editor.inlayHints.enabled",
        croft: "disable_inlay_hints",
        convert: off_means_disabled,
    },
    SettingMap {
        vscode: "editor.autoClosingBrackets",
        croft: "disable_auto_close_pairs",
        convert: never_means_disabled,
    },
    SettingMap {
        vscode: "debug.inlineValues",
        croft: "disable_inline_values",
        convert: off_means_disabled,
    },
    SettingMap {
        vscode: "debug.saveBeforeStart",
        croft: "disable_save_before_debug",
        convert: none_means_disabled,
    },
    SettingMap {
        vscode: "workbench.editor.enablePreviewFromQuickOpen",
        croft: "quick_open_preview",
        convert: as_bool,
    },
    SettingMap {
        vscode: "editor.wordWrap",
        croft: "word_wrap",
        convert: |v| match v.as_str()? {
            "on" | "off" => Some(v.clone()),
            _ => None,
        },
    },
    SettingMap {
        vscode: "editor.minimap.enabled",
        croft: "layout",
        convert: |v| Some(serde_json::json!({"minimap": v.as_bool()?})),
    },
    SettingMap {
        vscode: "editor.renderWhitespace",
        croft: "render_whitespace",
        convert: as_whitespace_mode,
    },
    SettingMap {
        vscode: "editor.rulers",
        croft: "rulers",
        convert: as_rulers,
    },
    SettingMap {
        vscode: "editor.wordBasedSuggestions",
        croft: "word_based_suggestions",
        convert: as_word_suggestions,
    },
    SettingMap {
        vscode: "terminal.integrated.scrollback",
        croft: "terminal_scrollback",
        convert: as_scrollback,
    },
    SettingMap {
        vscode: "terminal.integrated.copyOnSelection",
        croft: "copy_on_select",
        convert: as_bool,
    },
    SettingMap {
        vscode: "explorer.compactFolders",
        croft: "disable_compact_folders",
        convert: negated,
    },
    SettingMap {
        vscode: "files.exclude",
        croft: "files_exclude",
        convert: as_enabled_globs,
    },
    SettingMap {
        vscode: "search.exclude",
        croft: "search_exclude",
        convert: as_enabled_globs,
    },
    SettingMap {
        vscode: "files.associations",
        croft: "files_associations",
        convert: as_associations,
    },
    SettingMap {
        vscode: "files.encoding",
        croft: "files_encoding",
        convert: as_encoding,
    },
];

/// VS Code command id to croft palette command id.
///
/// Deliberately partial. Every entry here is a command whose croft equivalent
/// does the same thing; a VS Code command with no true counterpart is left
/// out so the import reports it rather than binding the user's chord to
/// something that merely sounds similar.
/// `editor.action.showHover` was once mapped to `peek_definition`, which
/// opens a different thing entirely, then left out until croft had a hover
/// command of its own: it maps to `show_hover` (#1518).
/// `editor.action.revealDefinition` was once mapped to
/// `mouse_go_to_definition_at_click`, which reads the last POINTER position;
/// it now maps to the caret-driven `go_to_definition` (#1212).
const COMMANDS: &[(&str, &str)] = &[
    ("workbench.action.files.save", "save_file"),
    // The GitHub Pull Requests extension's share commands, and the built-in
    // GitHub extension's Open on GitHub (#1610).
    ("issue.copyGithubPermalink", "git_copy_permalink"),
    ("issue.copyGithubHeadLink", "git_copy_head_link"),
    ("issue.openGithubPermalink", "git_open_on_remote"),
    ("github.openOnGitHub", "git_open_on_remote"),
    ("git.createTag", "git_create_tag"),
    ("git.pushTags", "git_push_tags"),
    ("git.deleteRemoteTag", "git_delete_remote_tag"),
    ("git.commit", "git_commit"),
    ("git.push", "git_push"),
    ("git.pull", "git_pull"),
    ("git.sync", "git_sync"),
    ("git.checkout", "git_checkout_to"),
    ("git.stash", "git_stash"),
    ("workbench.action.files.saveAs", "save_as"),
    ("workbench.action.files.revert", "revert_file"),
    ("workbench.action.files.saveAll", "save_all"),
    ("explorer.newFile", "new_file"),
    (
        "workbench.action.files.newUntitledFile",
        "new_untitled_file",
    ),
    ("explorer.newFolder", "new_folder"),
    ("git.viewStash", "git_view_stash"),
    ("editor.action.selectAll", "select_all"),
    ("workbench.action.quickOpen", "quick_open"),
    ("workbench.action.editor.nextChange", "next_change"),
    ("workbench.action.editor.previousChange", "previous_change"),
    ("editor.action.marker.next", "next_problem_in_file"),
    ("editor.action.marker.nextInFiles", "next_problem"),
    ("editor.action.marker.prev", "previous_problem_in_file"),
    ("editor.action.marker.prevInFiles", "previous_problem"),
    ("workbench.action.gotoSymbol", "go_to_symbol"),
    ("workbench.action.showAllSymbols", "go_to_workspace_symbol"),
    ("workbench.action.closeActiveEditor", "close_editor"),
    (
        "workbench.action.reopenClosedEditor",
        "reopen_closed_editor",
    ),
    ("workbench.action.closeOtherEditors", "close_other_editors"),
    (
        "workbench.action.closeEditorsToTheRight",
        "close_editors_to_the_right",
    ),
    (
        "workbench.action.closeUnmodifiedEditors",
        "close_saved_editors",
    ),
    ("workbench.action.closeAllEditors", "close_all_editors"),
    ("workbench.action.pinEditor", "pin_editor"),
    ("workbench.action.unpinEditor", "unpin_editor"),
    ("workbench.action.keepEditor", "keep_editor"),
    (
        "workbench.action.moveEditorLeftInGroup",
        "move_editor_left_in_group",
    ),
    (
        "workbench.action.moveEditorRightInGroup",
        "move_editor_right_in_group",
    ),
    (
        "workbench.action.moveEditorToNextGroup",
        "move_editor_to_next_group",
    ),
    (
        "workbench.action.moveEditorToPreviousGroup",
        "move_editor_to_previous_group",
    ),
    ("workbench.action.splitEditor", "split_editor"),
    (
        "workbench.action.toggleSidebarVisibility",
        "toggle_side_bar",
    ),
    (
        "workbench.action.toggleAuxiliaryBar",
        "toggle_secondary_side_bar",
    ),
    (
        "workbench.action.terminal.toggleTerminal",
        "toggle_terminal",
    ),
    ("workbench.action.terminal.new", "new_terminal"),
    ("workbench.action.terminal.focusNext", "focus_next_terminal"),
    (
        "workbench.action.terminal.focusPrevious",
        "focus_previous_terminal",
    ),
    ("workbench.action.focusLeftGroup", "focus_left_editor_group"),
    (
        "workbench.action.focusRightGroup",
        "focus_right_editor_group",
    ),
    ("workbench.action.terminal.focus", "focus_terminal"),
    ("workbench.action.terminal.clear", "terminal_clear"),
    ("workbench.action.terminal.rename", "terminal_rename"),
    ("workbench.action.terminal.kill", "terminal_kill"),
    ("workbench.action.terminal.split", "terminal_split"),
    (
        "workbench.action.terminal.newWithProfile",
        "terminal_new_with_profile",
    ),
    (
        "workbench.action.terminal.runSelectedText",
        "run_selected_text",
    ),
    ("workbench.actions.view.problems", "show_problems"),
    ("workbench.action.toggleZenMode", "toggle_zen_mode"),
    ("editor.action.toggleWordWrap", "toggle_word_wrap"),
    ("editor.action.toggleMinimap", "toggle_minimap"),
    (
        "workbench.action.toggleActivityBarVisibility",
        "toggle_activity_bar",
    ),
    (
        "workbench.action.toggleStatusbarVisibility",
        "toggle_status_bar",
    ),
    (
        "workbench.action.toggleSidebarPosition",
        "toggle_side_bar_position",
    ),
    ("workbench.action.customizeLayout", "customize_layout"),
    ("workbench.view.explorer", "show_explorer"),
    ("breadcrumbs.focusAndSelect", "breadcrumbs_focus_and_select"),
    ("workbench.view.search", "show_search"),
    ("workbench.action.replaceInFiles", "replace_in_files"),
    ("toggleSearchCaseSensitive", "search_toggle_match_case"),
    ("toggleSearchWholeWord", "search_toggle_whole_word"),
    ("toggleSearchRegex", "search_toggle_regex"),
    (
        "workbench.action.search.toggleQueryDetails",
        "search_toggle_details",
    ),
    ("workbench.view.scm", "show_source_control"),
    ("workbench.view.debug", "show_run_debug"),
    ("workbench.view.testing", "show_testing"),
    ("workbench.view.extensions", "show_extensions"),
    ("workbench.action.openSettings", "open_settings"),
    ("workbench.action.openSettingsJson", "open_settings_json"),
    (
        "workbench.action.openGlobalKeybindingsFile",
        "open_keybindings_json",
    ),
    (
        "workbench.action.openGlobalKeybindings",
        "keyboard_shortcuts",
    ),
    ("editor.action.formatDocument", "format_document"),
    ("editor.action.formatSelection", "format_selection"),
    ("editor.action.commentLine", "toggle_line_comment"),
    ("editor.action.blockComment", "toggle_block_comment"),
    ("editor.action.quickFix", "quick_fix"),
    ("editor.action.sourceAction", "source_action"),
    ("editor.action.organizeImports", "organize_imports"),
    ("editor.action.peekDefinition", "peek_definition"),
    ("editor.action.referenceSearch.trigger", "peek_references"),
    ("editor.action.revealDefinition", "go_to_definition"),
    ("editor.action.goToReferences", "go_to_references"),
    ("editor.action.revealDeclaration", "go_to_declaration"),
    ("editor.action.goToTypeDefinition", "go_to_type_definition"),
    ("editor.action.goToImplementation", "go_to_implementations"),
    ("editor.action.rename", "rename_symbol"),
    ("editor.action.triggerSuggest", "trigger_suggest"),
    ("editor.action.showHover", "show_hover"),
    (
        "editor.action.triggerParameterHints",
        "trigger_parameter_hints",
    ),
    ("editor.action.startFindReplaceAction", "replace_in_file"),
    ("toggleFindInSelection", "toggle_find_in_selection"),
    ("editor.action.moveLinesUpAction", "move_line_up"),
    ("editor.action.moveLinesDownAction", "move_line_down"),
    ("editor.action.copyLinesUpAction", "copy_line_up"),
    ("editor.action.copyLinesDownAction", "copy_line_down"),
    ("editor.action.deleteLines", "delete_line"),
    ("deleteAllRight", "kill_to_end_of_line"),
    ("editor.action.joinLines", "join_lines"),
    ("rust-analyzer.expandMacro", "rust_expand_macro"),
    ("rust-analyzer.parentModule", "rust_parent_module"),
    ("rust-analyzer.openCargoToml", "rust_open_cargo_toml"),
    (
        "rust-analyzer.rebuildProcMacros",
        "rust_rebuild_proc_macros",
    ),
    ("rust-analyzer.reloadWorkspace", "rust_reload_workspace"),
    ("editor.action.insertLineAfter", "insert_line_below"),
    ("editor.action.insertLineBefore", "insert_line_above"),
    ("editor.action.transformToUppercase", "transform_upper"),
    ("editor.action.transformToLowercase", "transform_lower"),
    ("editor.action.transformToTitlecase", "transform_title"),
    ("editor.action.transformToSnakecase", "transform_snake"),
    ("editor.action.transformToCamelcase", "transform_camel"),
    ("editor.action.transformToPascalcase", "transform_pascal"),
    ("editor.action.transformToKebabcase", "transform_kebab"),
    (
        "editor.action.trimTrailingWhitespace",
        "trim_trailing_whitespace",
    ),
    ("editor.action.indentationToSpaces", "indentation_to_spaces"),
    ("editor.action.indentationToTabs", "indentation_to_tabs"),
    (
        "editor.emmet.action.wrapWithAbbreviation",
        "emmet_wrap_with_abbreviation",
    ),
    ("editor.emmet.action.removeTag", "emmet_remove_tag"),
    ("editor.emmet.action.updateTag", "emmet_update_tag"),
    ("editor.emmet.action.balanceOut", "emmet_balance_outward"),
    ("editor.emmet.action.balanceIn", "emmet_balance_inward"),
    ("editor.emmet.action.matchTag", "emmet_match_tag"),
    ("editor.action.insertCursorAbove", "add_cursor_above"),
    ("editor.action.insertCursorBelow", "add_cursor_below"),
    ("cursorColumnSelectUp", "column_select_up"),
    ("cursorColumnSelectDown", "column_select_down"),
    ("cursorColumnSelectLeft", "column_select_left"),
    ("cursorColumnSelectRight", "column_select_right"),
    ("cursorColumnSelectPageUp", "column_select_page_up"),
    ("cursorColumnSelectPageDown", "column_select_page_down"),
    (
        "editor.action.toggleColumnSelection",
        "toggle_column_selection",
    ),
    (
        "editor.action.addSelectionToNextFindMatch",
        "add_selection_to_next_match",
    ),
    ("editor.action.selectHighlights", "select_all_occurrences"),
    (
        "editor.action.insertCursorAtEndOfEachLineSelected",
        "add_cursors_to_line_ends",
    ),
    ("expandLineSelection", "expand_line_selection"),
    ("editor.action.smartSelect.expand", "expand_selection"),
    ("editor.action.smartSelect.shrink", "shrink_selection"),
    ("editor.action.jumpToBracket", "jump_to_bracket"),
    ("editor.action.selectToBracket", "select_to_bracket"),
    ("editor.foldAll", "fold_all"),
    ("editor.unfoldAll", "unfold_all"),
    ("editor.toggleFold", "toggle_fold"),
    ("editor.foldLevel1", "fold_level_1"),
    ("editor.foldLevel2", "fold_level_2"),
    ("editor.foldLevel3", "fold_level_3"),
    ("editor.foldLevel4", "fold_level_4"),
    ("editor.foldLevel5", "fold_level_5"),
    ("editor.foldLevel6", "fold_level_6"),
    ("editor.foldLevel7", "fold_level_7"),
    ("editor.foldRecursively", "fold_recursively"),
    ("editor.unfoldRecursively", "unfold_recursively"),
    ("markdown.showPreview", "toggle_markdown_preview"),
    (
        "markdown.showPreviewToSide",
        "open_markdown_preview_to_side",
    ),
    ("workbench.action.tasks.build", "run_build_task"),
    ("workbench.action.tasks.runTask", "run_task"),
    ("workbench.action.tasks.reRunTask", "rerun_last_task"),
    ("testing.runAll", "testing_run_all"),
    ("testing.runCurrentFile", "testing_run_file"),
    ("testing.reRunFailTests", "testing_rerun_failed"),
    ("testing.reRunLastRun", "testing_rerun_last"),
    ("workbench.action.debug.start", "start_debugging"),
    ("workbench.action.debug.stop", "stop_debugging"),
    ("workbench.action.debug.restart", "restart_debugging"),
    ("workbench.action.debug.pause", "pause_debugging"),
    ("workbench.action.debug.stepOver", "step_over"),
    ("workbench.action.debug.continue", "continue"),
    ("workbench.action.debug.stepInto", "step_into"),
    ("workbench.action.debug.stepOut", "step_out"),
    ("editor.debug.action.stepIntoTargets", "step_into_target"),
    ("editor.debug.action.toggleBreakpoint", "toggle_breakpoint"),
    ("undo", "undo"),
    ("redo", "redo"),
    ("references-view.showCallHierarchy", "show_incoming_calls"),
    ("editor.showCallHierarchy", "show_incoming_calls"),
    ("workbench.action.navigateBack", "navigate_back"),
    ("workbench.action.navigateForward", "navigate_forward"),
];

/// Where each VS Code-family product keeps its installed extensions: beside
/// its own dot-directory in the home, not under the user directory being
/// imported. Keyed by the product folder that holds `User`.
const EXTENSION_DIRS: &[(&str, &str)] = &[
    ("Code", ".vscode"),
    ("Code - Insiders", ".vscode-insiders"),
    ("VSCodium", ".vscode-oss"),
    ("Cursor", ".cursor"),
    ("Windsurf", ".windsurf"),
];

/// The extensions directories to search for the profile's colour theme.
///
/// A user directory that belongs to a known product yields that product's
/// directory alone, so a Cursor import does not pick up a same-named theme
/// from a stale VS Code install. Anything else (a `--from` pointing at a
/// copy) probes every product, most standard first.
pub fn theme_extension_dirs_under(home: &Path, user_dir: &Path) -> Vec<PathBuf> {
    let product = user_dir
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str());
    if let Some(dot) = product.and_then(|p| {
        EXTENSION_DIRS
            .iter()
            .find(|(name, _)| *name == p)
            .map(|(_, dot)| *dot)
    }) {
        return vec![home.join(dot).join("extensions")];
    }
    EXTENSION_DIRS
        .iter()
        .map(|(_, dot)| home.join(dot).join("extensions"))
        .collect()
}

/// [`theme_extension_dirs_under`] for this machine's home.
pub fn theme_extension_dirs(user_dir: &Path) -> Vec<PathBuf> {
    // `discover_profiles` finds a Windows profile through APPDATA, where
    // HOME is usually unset; the extensions live under the user profile.
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    match home.map(PathBuf::from) {
        Some(home) => theme_extension_dirs_under(&home, user_dir),
        None => Vec::new(),
    }
}

/// The `(name, version)` of an extension directory, `publisher.name-1.2.3`,
/// for ordering: name ascending, version descending, so the first match is
/// the newest install. VS Code prunes old versions lazily, so two side by
/// side is the ordinary state, and byte order would put `1.10.0` before
/// `1.9.0` and `2.0.0`.
fn extension_order(dir: &Path) -> (String, std::cmp::Reverse<Vec<u64>>) {
    let name = dir.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    let (stem, version) = name.rsplit_once('-').unwrap_or((name, ""));
    let parts: Vec<u64> = version
        .split('.')
        .map(|p| {
            p.trim_end_matches(|c: char| !c.is_ascii_digit())
                .parse()
                .unwrap_or(0)
        })
        .collect();
    (stem.to_string(), std::cmp::Reverse(parts))
}

/// Every theme JSON an installed extension contributes under `label`,
/// newest install of each extension first.
///
/// `workbench.colorTheme` holds the theme's picker label, or its `id` when
/// the extension declares one, so both are matched. A `path` that is
/// absolute or climbs out of its extension directory is skipped: the
/// manifest is trusted to describe its own files, not to name others.
pub fn find_installed_themes(label: &str, extension_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for dir in extension_dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        let mut extensions: Vec<PathBuf> =
            entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        extensions.sort_by_key(|p| extension_order(p));
        for ext in extensions {
            let Ok(raw) = std::fs::read_to_string(ext.join("package.json")) else {
                continue;
            };
            let Ok(pkg) = serde_json::from_str::<Value>(&raw) else {
                continue;
            };
            let Some(themes) = pkg["contributes"]["themes"].as_array() else {
                continue;
            };
            for theme in themes {
                let named =
                    theme["id"].as_str() == Some(label) || theme["label"].as_str() == Some(label);
                let Some(rel) = theme["path"].as_str().filter(|_| named) else {
                    continue;
                };
                let rel = Path::new(rel);
                let escapes = rel.is_absolute()
                    || rel
                        .components()
                        .any(|c| matches!(c, std::path::Component::ParentDir));
                if !escapes {
                    found.push(ext.join(rel));
                }
            }
        }
    }
    found
}

/// The VS Code colour theme an import resolved: where it came from and what
/// `croft theme-import` made of it.
#[derive(Debug, Clone)]
pub struct ThemeSource {
    /// The `workbench.colorTheme` value.
    pub label: String,
    /// The theme JSON inside the installed extension.
    pub path: PathBuf,
    /// The croft theme, ready to install.
    pub converted: crate::vscode_theme::Converted,
}

/// What an import would do, or did.
#[derive(Debug, Default)]
pub struct Report {
    /// The colour theme, when `workbench.colorTheme` named an installed
    /// extension theme. Its id is also in `settings` under `theme`.
    pub theme: Option<ThemeSource>,
    /// Croft settings this import would write, as `key = value` lines.
    pub settings: BTreeMap<String, Value>,
    /// VS Code settings keys with no croft equivalent.
    pub unmapped_settings: Vec<String>,
    /// Croft keybinding rows, ready to serialise: key, command, and the
    /// croft `when` context the VS Code row was scoped to (#1436).
    pub keybindings: Vec<(String, String, Option<String>)>,
    /// VS Code keybinding rows dropped, with the reason.
    pub dropped_keybindings: Vec<String>,
    /// Snippet name to its croft entry.
    pub snippets: Map<String, Value>,
    /// Values croft already has, which the import left alone.
    pub conflicts: Vec<String>,
    /// Files croft DECLINED to write, and why. Separate from `conflicts`
    /// because they are a different fact: a conflict means croft kept what
    /// was already there, a refusal means croft wrote nothing at all. Folding
    /// them together let one heading serve two meanings, and let the closing
    /// line tell a user "nothing changed because nothing needed to" when the
    /// truth was "croft declined to write".
    pub refusals: Vec<String>,
    /// Anything that went wrong short of failing the import.
    pub warnings: Vec<String>,
    /// For each key in `snippets`, the VS Code name and scope it came from.
    snippet_origins: BTreeMap<String, (String, String)>,
}

impl Report {
    pub fn is_empty(&self) -> bool {
        self.settings.is_empty() && self.keybindings.is_empty() && self.snippets.is_empty()
    }
}

fn read_jsonc(path: &Path) -> Result<Option<Value>> {
    if !path.is_file() {
        return Ok(None);
    }
    let raw =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    // `crate::jsonc::strip_jsonc` walks CHARS. The copy that used to live in
    // `workspace.rs` walked bytes and mangled any non-ASCII value (#396),
    // which a settings file carries routinely in paths and snippet bodies;
    // it was deleted in favour of this one rather than repaired.
    let stripped = crate::jsonc::strip_jsonc(&raw);
    if stripped.trim().is_empty() {
        return Ok(None);
    }
    let value =
        serde_json::from_str(&stripped).with_context(|| format!("parsing {}", path.display()))?;
    Ok(Some(value))
}

/// Map a VS Code settings object onto croft's keys.
///
/// THE mapping, used by both callers: this importer and the
/// `.vscode/settings.json` workspace layer in [`crate::config_layers`].
/// They had a table each, and the tables had already drifted (one treated
/// `files.autoSave: "onWindowChange"` as a save-on-focus-change, the other
/// ignored it), so the same file meant different things depending on which
/// path read it.
///
/// Returns the croft settings, the VS Code keys with no croft equivalent,
/// and any lossy conversions worth reporting.
pub fn map_settings(
    obj: &Map<String, Value>,
) -> (BTreeMap<String, Value>, Vec<String>, Vec<String>) {
    let mut settings: BTreeMap<String, Value> = BTreeMap::new();
    let mut unmapped: Vec<String> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();
    for (key, value) in obj {
        if let Some(ids) = language_block_ids(key) {
            // `"[typescript]": { "editor.defaultFormatter": … }`, also as
            // `"[javascript][typescript]"` (#1499): the formatter each
            // language names. A grouped block keeps its whole key
            // (`javascript][typescript`) so a layer's grouped block does
            // not overwrite another layer's single-language one, which
            // VS Code ranks above it. An explicit `null` is kept as "" so
            // it still shadows the formatter named for every file. The
            // block's other keys map per language (#1440).
            let mut block = value.clone();
            if let Some(formatter) = block.get("editor.defaultFormatter").and_then(as_string) {
                if let Some(b) = block.as_object_mut() {
                    b.remove("editor.defaultFormatter");
                }
                let formatter = if formatter.is_null() {
                    Value::from("")
                } else {
                    formatter
                };
                let map = settings
                    .entry(String::from("language_formatters"))
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Some(map) = map.as_object_mut() {
                    map.insert(ids.join("]["), formatter);
                }
            }
            map_language_block(
                key,
                &ids,
                &block,
                &mut settings,
                &mut unmapped,
                &mut warnings,
            );
            continue;
        }
        if key == "files.associations" {
            let rejected = rejected_associations(value);
            if !rejected.is_empty() {
                let none_kept = as_associations(value).is_none();
                unmapped.extend(rejected);
                if none_kept {
                    continue;
                }
            }
        }
        match SETTINGS.iter().find(|m| m.vscode == key) {
            Some(map) => match (map.convert)(value) {
                Some(converted) => {
                    if key == "editor.renderWhitespace" && converted != *value {
                        warnings.push(format!(
                            "editor.renderWhitespace {value} has no croft mode; using {converted}"
                        ));
                    }
                    settings.insert(map.croft.to_string(), converted);
                }
                None => unmapped.push(format!(
                    "{key} (croft has {}, but not for this value: {value})",
                    map.croft
                )),
            },
            None => {
                // `files.autoSave` sets two croft prefs, so it is handled
                // here rather than in the one-to-one table.
                if let Some(mode) = value.as_str().filter(|_| key == "files.autoSave") {
                    // Only the values VS Code actually defines are
                    // authoritative. Treating any string as one meant a TYPO
                    // ("afterDelayy") emitted `false, false` and silently
                    // turned the user's auto-save off through the workspace
                    // layer; the mapper this replaced matched three values and
                    // emitted nothing for anything else.
                    let (delay, focus) = match mode {
                        "afterDelay" => (true, false),
                        "onFocusChange" | "onWindowChange" => (false, true),
                        "off" => (false, false),
                        _ => {
                            unmapped.push(format!("{key} (unrecognised value: {value})"));
                            continue;
                        }
                    };
                    settings.insert(String::from("auto_save"), Value::from(delay));
                    settings.insert(
                        String::from("auto_save_on_focus_change"),
                        Value::from(focus),
                    );
                    continue;
                }
                if crate::lsp::settings::import_section(&mut settings, key, value) {
                    continue;
                }
                unmapped.push(key.clone());
            }
        }
    }
    unmapped.sort();
    unmapped.dedup();
    (settings, unmapped, warnings)
}

/// The language ids of a VS Code language block key (#1440): `[python]` is
/// `python`, `[javascript][typescript]` both. `None` for any other key.
fn language_block_ids(key: &str) -> Option<Vec<String>> {
    let inner = key.strip_prefix('[')?.strip_suffix(']')?;
    let ids: Vec<String> = inner.split("][").map(str::trim).map(String::from).collect();
    ids.iter()
        .all(|id| !id.is_empty() && !id.contains(['[', ']']))
        .then_some(ids)
}

/// Map one `"[id]": { … }` block (#1440) into `languages.<id>`, for each of
/// its ids. croft keys languages by VS Code's own ids, so they carry over
/// as they are. A key inside that croft maps but only globally, or does not
/// map at all, is reported with its block, as `[python] editor.rulers`.
fn map_language_block(
    key: &str,
    ids: &[String],
    value: &Value,
    settings: &mut BTreeMap<String, Value>,
    unmapped: &mut Vec<String>,
    warnings: &mut Vec<String>,
) {
    let Some(inner) = value.as_object() else {
        unmapped.push(format!("{key} (not an object: {value})"));
        return;
    };
    let (mapped, inner_unmapped, inner_warnings) = map_settings(inner);
    unmapped.extend(inner_unmapped.into_iter().map(|k| format!("{key} {k}")));
    warnings.extend(inner_warnings.into_iter().map(|w| format!("{key} {w}")));
    let mut block = Map::new();
    for (croft_key, v) in mapped {
        if crate::prefs::LANGUAGE_KEYS.contains(&croft_key.as_str()) {
            block.insert(croft_key, v);
        } else {
            let vscode = SETTINGS.iter().find(|m| m.croft == croft_key).map_or(
                if croft_key.starts_with("auto_save") {
                    "files.autoSave"
                } else {
                    croft_key.as_str()
                },
                |m| m.vscode,
            );
            unmapped.push(format!(
                "{key} {vscode} (croft has {croft_key} only for every language)"
            ));
        }
    }
    if block.is_empty() {
        return;
    }
    let languages = settings
        .entry(String::from("languages"))
        .or_insert_with(|| Value::Object(Map::new()));
    if let Value::Object(languages) = languages {
        for id in ids {
            let entry = languages
                .entry(id.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            if let Value::Object(entry) = entry {
                entry.extend(block.clone());
            }
        }
    }
}

/// Add imported `languages` blocks to the ones a config.json already has
/// (#1440), a setting at a time: a language's setting the config already
/// holds is kept and reported, like a top-level one. True when any was
/// added.
fn merge_languages(
    current: &mut Map<String, Value>,
    imported: &Map<String, Value>,
    conflicts: &mut Vec<String>,
) -> bool {
    let mut changed = false;
    for (id, block) in imported {
        let Some(block) = block.as_object() else {
            continue;
        };
        let entry = current
            .entry(id.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        let Value::Object(entry) = entry else {
            conflicts.push(format!(
                "config.json languages.{id}: kept {entry}, VS Code had {}",
                Value::Object(block.clone())
            ));
            continue;
        };
        for (key, value) in block {
            match entry.get(key) {
                Some(kept) if kept != value => conflicts.push(format!(
                    "config.json languages.{id}.{key}: kept {kept}, VS Code had {value}"
                )),
                Some(_) => {}
                None => {
                    entry.insert(key.clone(), value.clone());
                    changed = true;
                }
            }
        }
    }
    changed
}

/// Convert a VS Code `settings.json` document.
pub fn convert_settings(doc: &Value, report: &mut Report) {
    let Some(obj) = doc.as_object() else {
        report
            .warnings
            .push(String::from("settings.json is not a JSON object; skipped"));
        return;
    };
    let (settings, unmapped, warnings) = map_settings(obj);
    report.settings.extend(settings);
    report.unmapped_settings.extend(unmapped);
    report.warnings.extend(warnings);
    report.unmapped_settings.sort();
}

/// Convert a VS Code `keybindings.json` document.
pub fn convert_keybindings(doc: &Value, report: &mut Report) {
    let Some(rows) = doc.as_array() else {
        report.warnings.push(String::from(
            "keybindings.json is not a JSON array; skipped",
        ));
        return;
    };
    let mut seen: BTreeMap<(String, Option<String>), String> = BTreeMap::new();
    for row in rows {
        let Some(command) = row.get("command").and_then(Value::as_str) else {
            continue;
        };
        let Some(key) = row.get("key").and_then(Value::as_str) else {
            continue;
        };
        // A leading `-` is VS Code's "remove this default binding". croft's
        // defaults are its own, so there is nothing to remove.
        if let Some(removed) = command.strip_prefix('-') {
            report.dropped_keybindings.push(format!(
                "{key}: unbinding {removed} has no croft equivalent"
            ));
            continue;
        }
        // croft's `Chord::parse` splits on `+` only: a VS Code chord SEQUENCE
        // ("ctrl+k z") is not a chord croft can express, so writing one lands
        // a row croft skips with a warning at load. Reported here instead, so
        // every row this import writes is one croft can read.
        if key.split_whitespace().count() > 1 {
            report
                .dropped_keybindings
                .push(format!("{key}: croft has no multi-key chord sequences"));
            continue;
        }
        let Some((_, croft)) = COMMANDS.iter().find(|(vs, _)| *vs == command) else {
            report
                .dropped_keybindings
                .push(format!("{key}: no croft command matches {command}"));
            continue;
        };
        // The `when` was once never read (#1436), so a row VS Code scoped to
        // the editor fired from every pane, and one scoped to the terminal
        // fired everywhere BUT the terminal. Only the focus contexts croft
        // has are carried over; anything else is reported, not widened to a
        // global binding.
        let when = match row.get("when").and_then(Value::as_str).map(str::trim) {
            None | Some("") => None,
            Some(expr) => match when_context(expr) {
                Ok(ctx) => Some(ctx.to_string()),
                Err(reason) => {
                    report
                        .dropped_keybindings
                        .push(format!("{key}: {command} when \"{expr}\": {reason}"));
                    continue;
                }
            },
        };
        // A later row wins in VS Code too, within one context; rows for
        // different contexts are kept side by side.
        seen.insert((key.to_string(), when), (*croft).to_string());
    }
    report.keybindings = seen
        .into_iter()
        .map(|((key, when), command)| (key, command, when))
        .collect();
    report.dropped_keybindings.sort();
}

/// The croft `when` context for a VS Code `when` expression, or why there is
/// none (#1436). Only the plain focus keys translate; a compound expression
/// narrows the scope further than croft can, so it is never carried over.
fn when_context(expr: &str) -> Result<&'static str, &'static str> {
    match expr {
        "editorTextFocus" | "editorFocus" => Ok("editor"),
        "filesExplorerFocus" | "explorerViewletFocus" => Ok("file_tree"),
        "terminalFocus" => Err("croft does not apply user chords inside the terminal"),
        _ => Err("croft has no equivalent for this condition"),
    }
}

/// Convert one VS Code snippets file. `language` comes from the file name for
/// `snippets/<language>.json`, and is `None` for a `.code-snippets` file,
/// whose entries carry their own scope.
pub fn convert_snippets(doc: &Value, language: Option<&str>, report: &mut Report) {
    let Some(obj) = doc.as_object() else {
        report.warnings.push(String::from(
            "a snippets file is not a JSON object; skipped",
        ));
        return;
    };
    for (name, body) in obj {
        let Some(entry) = body.as_object() else {
            continue;
        };
        if entry.get("prefix").is_none() || entry.get("body").is_none() {
            report
                .warnings
                .push(format!("snippet {name:?} has no prefix or body; skipped"));
            continue;
        }
        let mut out = entry.clone();
        // Warn when a snippet uses a VS Code regex transform (`${1/.../.../}`
        // or `${VAR/.../.../}`), which croft does not expand yet (#914). The
        // snippet is still imported so its surrounding text and stops work.
        let joined_body = match entry.get("body") {
            Some(Value::String(s)) => s.clone(),
            Some(Value::Array(lines)) => lines
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n"),
            _ => String::new(),
        };
        let limits = crate::snippets::import_limitations(&joined_body);
        if limits.transform {
            report.warnings.push(format!(
                "snippet {name:?} uses a regex transform (`${{.../.../}}`), which croft leaves unexpanded"
            ));
        }
        if limits.choice {
            report.warnings.push(format!(
                "snippet {name:?} includes a choice. croft inserts the first option without a picker"
            ));
        }
        // croft carries the language in a `scope` field; VS Code carries it
        // in the FILE NAME for per-language snippets, so it is recovered here
        // or the snippet would silently widen to every language.
        if let Some(lang) = language {
            out.entry("scope")
                .or_insert_with(|| Value::from(lang.to_string()));
        }
        let key = snippet_key(name, &out, report);
        report.snippets.insert(key, Value::Object(out));
    }
}

/// The scope a converted snippet is for, as its key names it: its `scope`
/// field, or every language.
fn snippet_scope(snippet: &serde_json::Map<String, Value>) -> String {
    snippet
        .get("scope")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("all languages")
        .to_string()
}

/// The key `snippet`, named `name` in its VS Code file, goes under in
/// croft's one snippets map (#1178). VS Code scopes a name to its file, so
/// `main` in python.json and in rust.json are two snippets: when another
/// scope already holds the name, both are keyed `name (scope)`. A second
/// one for the same scope replaces the first, and the report says so.
/// Which name and scope each key came from is tracked rather than read back
/// from the key's text, so a snippet literally named `main (python)` is never
/// taken for a generated key and overwritten.
fn snippet_key(
    name: &str,
    snippet: &serde_json::Map<String, Value>,
    report: &mut Report,
) -> String {
    let scope = snippet_scope(snippet);
    let origin = (name.to_string(), scope.clone());
    if let Some(key) = report
        .snippet_origins
        .iter()
        .find(|(_, o)| **o == origin)
        .map(|(k, _)| k.clone())
    {
        report.warnings.push(format!(
            "snippet {name:?} is defined twice for {scope}; kept the later one"
        ));
        return key;
    }
    let shared = report.snippet_origins.values().any(|(n, _)| n == name);
    let key = if shared {
        // The one still under the bare name moves to its own qualified key.
        if let Some((_, prev_scope)) = report.snippet_origins.remove(name) {
            let prev = report.snippets.remove(name).expect("origin tracks a key");
            let moved = free_snippet_key(report, format!("{name} ({prev_scope})"));
            report.snippets.insert(moved.clone(), prev);
            report
                .snippet_origins
                .insert(moved, (name.to_string(), prev_scope));
        }
        free_snippet_key(report, format!("{name} ({scope})"))
    } else {
        free_snippet_key(report, name.to_string())
    };
    report.snippet_origins.insert(key.clone(), origin);
    key
}

/// `base`, or `base 2`, `base 3`, ... when a snippet with another name or
/// scope already holds it.
fn free_snippet_key(report: &Report, base: String) -> String {
    if !report.snippets.contains_key(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base} {n}"))
        .find(|k| !report.snippets.contains_key(k))
        .expect("an unused key exists")
}

/// Match a VS Code `workbench.colorTheme` label against croft's bundled themes
/// (case-insensitively by display label, plus VS Code's built-in display names
/// for croft's Light and High Contrast themes).
fn bundled_theme_id(label: &str) -> Option<&'static str> {
    let trimmed = label.trim();
    let themes = crate::theme::Theme::all();
    if let Some(t) = themes
        .iter()
        .find(|t| t.label().eq_ignore_ascii_case(trimmed))
    {
        return Some(t.id());
    }
    let alias = if trimmed.eq_ignore_ascii_case("Default Light Modern")
        || trimmed.eq_ignore_ascii_case("Light Modern")
    {
        Some("light")
    } else if trimmed.eq_ignore_ascii_case("Default High Contrast") {
        Some("hc-black")
    } else if trimmed.eq_ignore_ascii_case("Default High Contrast Light") {
        Some("hc-light")
    } else {
        None
    };
    alias.and_then(|id| themes.iter().find(|t| t.id() == id).map(|t| t.id()))
}

/// Turn `workbench.colorTheme` into a croft theme, when it can be.
///
/// The setting is the one the user sees all day, and listing it as "croft
/// has no equivalent" when the theme is sitting in their extensions
/// directory or already bundled in croft is the wrong answer. When the label
/// names an installed extension theme, it goes through the same conversion as
/// `croft theme-import` and croft's `theme` setting follows the converted id.
/// When no installed extension matches, croft checks its bundled themes (such
/// as Monokai, Solarized Dark, One Dark Pro, Dracula, Nord, GitHub Dark,
/// Light Modern, and High Contrast) and selects that built-in id directly.
/// Other VS Code built-in themes (Dark+, Abyss, ...) live inside the app
/// bundle and are not shipped by croft, so the key stays unmapped and a
/// warning says how to import the file by hand.
fn resolve_color_theme(label: &str, extension_dirs: &[PathBuf], report: &mut Report) {
    let mut matches = find_installed_themes(label, extension_dirs).into_iter();
    let Some(path) = matches.next() else {
        if let Some(id) = bundled_theme_id(label) {
            report
                .settings
                .insert(String::from("theme"), Value::from(id));
            report
                .unmapped_settings
                .retain(|k| k != "workbench.colorTheme");
            return;
        }
        report.warnings.push(format!(
            "workbench.colorTheme {label:?} is not an installed extension theme (a built-in VS \
             Code theme lives in the app, not the extensions directory); to bring it over, run \
             `croft theme-import <theme.json>` on its file"
        ));
        return;
    };
    // A label is not unique across extensions (several ship a "Dark"), so
    // say which one was taken when there was a choice.
    let alternates: Vec<String> = matches.map(|p| p.display().to_string()).collect();
    if !alternates.is_empty() {
        report.warnings.push(format!(
            "workbench.colorTheme {label:?} matches more than one installed theme; took {} \
             and ignored {}",
            path.display(),
            alternates.join(", ")
        ));
    }
    match crate::vscode_theme::convert_file(&path, None) {
        Ok(converted) => {
            report
                .settings
                .insert(String::from("theme"), Value::from(converted.id.clone()));
            report
                .unmapped_settings
                .retain(|k| k != "workbench.colorTheme");
            report.theme = Some(ThemeSource {
                label: label.to_string(),
                path,
                converted,
            });
        }
        Err(err) => report.warnings.push(format!(
            "workbench.colorTheme {label:?} was found at {} but could not be converted: {err:#}",
            path.display()
        )),
    }
}

/// Read a whole VS Code user directory into a report.
pub fn scan_profile(dir: &Path) -> Result<Report> {
    scan_profile_with_extensions(dir, &theme_extension_dirs(dir))
}

/// [`scan_profile`] with explicit extension directories to resolve the
/// colour theme from.
pub fn scan_profile_with_extensions(dir: &Path, extension_dirs: &[PathBuf]) -> Result<Report> {
    let mut report = Report::default();
    if let Some(doc) = read_jsonc(&dir.join("settings.json"))? {
        convert_settings(&doc, &mut report);
        if let Some(label) = doc["workbench.colorTheme"].as_str() {
            resolve_color_theme(label, extension_dirs, &mut report);
        }
    }
    if let Some(doc) = read_jsonc(&dir.join("keybindings.json"))? {
        convert_keybindings(&doc, &mut report);
    }
    // VSCodeVim maps to croft's built-in Vim mode (#1286): a Vim user who
    // imports their profile starts croft in it rather than typing `dd`
    // into the first file they open.
    if vscodevim_installed(extension_dirs) {
        report
            .settings
            .insert(String::from("vim_mode"), Value::Bool(true));
    }
    let snippets_dir = dir.join("snippets");
    if snippets_dir.is_dir() {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(&snippets_dir)
            .with_context(|| format!("reading {}", snippets_dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .collect();
        // Deterministic order: two files defining the same snippet name must
        // resolve the same way on every run, or the import is not idempotent.
        entries.sort();
        for path in entries {
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            let language = match ext {
                "json" => path.file_stem().and_then(|s| s.to_str()),
                "code-snippets" => None,
                _ => continue,
            };
            if let Some(doc) = read_jsonc(&path)? {
                convert_snippets(&doc, language, &mut report);
            }
        }
    }
    Ok(report)
}

/// Whether VSCodeVim (`vscodevim.vim`) is installed in any of
/// `extension_dirs`, each holding `publisher.name-version` directories.
fn vscodevim_installed(extension_dirs: &[PathBuf]) -> bool {
    extension_dirs
        .iter()
        .filter_map(|d| std::fs::read_dir(d).ok())
        .flatten()
        .filter_map(|e| e.ok())
        .any(|e| e.path().is_dir() && extension_order(&e.path()).0 == "vscodevim.vim")
}

/// Whether `path` carries JSONC extras croft would destroy by rewriting it:
/// comments, or the trailing commas of a hand-edited file.
///
/// Named for extras rather than comments because that is what it detects. It
/// compares the raw text against the stripped text, which differs for a
/// trailing comma as much as for a comment, and calling it `carries_comments`
/// produced a refusal telling the user their comments were at risk in a file
/// that had none.
///
/// A merge here parses JSONC and writes back strict JSON, which drops every
/// comment. That is not hypothetical: croft SEEDS `keybindings.json` and
/// `snippets.json` from commented templates (`keymap::TEMPLATE`,
/// `snippets::TEMPLATE`), so the common case is a file whose explanatory
/// header this import would silently delete. Such a file is left alone and
/// its additions reported instead, which is the same posture as a value
/// conflict: croft says what it did not do rather than doing it quietly.
fn carries_jsonc_extras(path: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    raw != crate::jsonc::strip_jsonc(&raw)
}

/// Read a config file for merging, turning a PARSE failure into a per-file
/// refusal rather than an aborted run.
///
/// `read_jsonc`'s error propagated through `?`, so a single stray comma in
/// `config.json` stopped the whole import before it reached keybindings or
/// snippets. A stray comma is far likelier than the wrong JSON shape, so
/// the rarer half was handled and the common one was not.
///
/// `None` means "nothing usable here": either absent, which is ordinary, or
/// unreadable, which is reported. The caller distinguishes them by whether a
/// refusal was recorded.
fn read_or_refuse(path: &Path, report: &mut Report) -> (Option<Value>, bool) {
    match read_jsonc(path) {
        Ok(v) => (v, false),
        Err(e) => {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            report.refusals.push(format!(
                "{name} could not be read ({e}), so it was left untouched"
            ));
            // Unusable is NOT absent. Falling through to the absent path
            // started the merge from an empty map and wrote a fresh file over
            // the one croft could not read: the same data loss the
            // wrong-shape guard exists to prevent.
            (None, true)
        }
    }
}

/// Merge a report into croft's config files, leaving existing values alone.
///
/// Returns the files written. An existing value is never replaced: someone
/// who has already tuned croft must not lose it to a one-shot import, and
/// leaving it alone is also what makes a second run a no-op.
pub fn apply(report: &mut Report) -> Result<Vec<PathBuf>> {
    apply_into_dirs(
        &crate::paths::config_dir(),
        &crate::lsp::manifest::user_extensions_dir(),
        report,
    )
}

/// [`apply_into_dirs`] with the theme installed under `<dir>/extensions`,
/// for tests.
#[cfg(test)]
pub fn apply_into(dir: &Path, report: &mut Report) -> Result<Vec<PathBuf>> {
    apply_into_dirs(dir, &dir.join("extensions"), report)
}

/// [`apply`] into an explicit config directory and extensions directory.
///
/// Split out so a test can drive the REAL write path. The previous test
/// asserted on `carries_comments`, the predicate, and never called `apply`:
/// unwiring the guard at all three call sites left every test passing while
/// the import destroyed croft's own commented templates. Nothing here
/// touches the environment, because the test binary runs its tests on
/// threads of one process.
pub fn apply_into_dirs(
    dir: &Path,
    extensions_dir: &Path,
    report: &mut Report,
) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut written = Vec::new();

    // The theme goes in first: `settings` already carries `theme = <id>`,
    // and a config that names a theme whose manifest is missing is worse
    // than one that names none.
    if let Some(theme) = &report.theme {
        let installed = crate::vscode_theme::install_into(extensions_dir, &theme.converted)
            .with_context(|| format!("installing theme {:?}", theme.label))?;
        written.push(installed.path);
    }

    let mut wrong_shape;
    if !report.settings.is_empty() {
        let path = dir.join("config.json");
        if carries_jsonc_extras(&path) {
            report.refusals.push(String::from(
                "config.json: left untouched, because rewriting it would drop its comments or hand formatting. Add the entries above by hand.",
            ));
        } else {
            // "Parsed, but not the expected shape" is not "absent". Treating
            // them alike OVERWROTE a config.json holding an array or a scalar
            // with a fresh object and discarded the user's content silently,
            // which is the opposite of this module's stated posture.
            let (doc, unusable) = read_or_refuse(&path, report);
            wrong_shape = unusable;
            let mut existing: Map<String, Value> = match doc {
                Some(Value::Object(m)) => m,
                Some(_) => {
                    report.refusals.push(String::from(
                        "config.json is not a JSON object, so it was left untouched",
                    ));
                    wrong_shape = true;
                    Map::new()
                }
                None => Map::new(),
            };
            let mut changed = false;
            for (key, value) in &report.settings {
                // The minimap is one member of layout, not a request to
                // replace the user's other Customize Layout settings.
                if key == "layout"
                    && let (Some(Value::Object(current)), Some(incoming)) =
                        (existing.get_mut(key), value.get("minimap"))
                {
                    match current.get("minimap") {
                        Some(kept) if kept != incoming => report.conflicts.push(format!(
                            "config.json layout.minimap: kept {kept}, VS Code had {incoming}"
                        )),
                        Some(_) => {}
                        None => {
                            current.insert("minimap".into(), incoming.clone());
                            changed = true;
                        }
                    }
                    continue;
                }
                if key == "languages"
                    && let (Some(Value::Object(current)), Value::Object(imported)) =
                        (existing.get_mut(key), value)
                {
                    changed |= merge_languages(current, imported, &mut report.conflicts);
                    continue;
                }
                if let Some(current) = existing.get(key) {
                    if current != value {
                        // The converted theme is installed either way (it is
                        // selectable), but the config still names the old
                        // one; a plain "kept X" reads as if nothing happened.
                        report.conflicts.push(if key == "theme" && report.theme.is_some() {
                            format!(
                                "config.json theme: kept {current}; the converted theme {value} \
                                 is installed and selectable under the gear menu, set \
                                 theme = {value} to switch"
                            )
                        } else {
                            format!("config.json {key}: kept {current}, VS Code had {value}")
                        });
                    }
                    continue;
                }
                existing.insert(key.clone(), value.clone());
                changed = true;
            }
            if changed && !wrong_shape {
                write_json(&path, &Value::Object(existing))?;
                written.push(path);
            }
        }
    }

    if !report.keybindings.is_empty() {
        let path = dir.join("keybindings.json");
        if carries_jsonc_extras(&path) {
            report.refusals.push(String::from(
                "keybindings.json: left untouched, because rewriting it would drop its comments or hand formatting. Add the entries above by hand.",
            ));
        } else {
            let (doc, unusable) = read_or_refuse(&path, report);
            wrong_shape = unusable;
            let mut rows: Vec<Value> = match doc {
                Some(Value::Array(a)) => a,
                Some(_) => {
                    report.refusals.push(String::from(
                        "keybindings.json is not a JSON array, so it was left untouched",
                    ));
                    wrong_shape = true;
                    Vec::new()
                }
                None => Vec::new(),
            };
            // A key is bound per context (#1436): an existing editor-only
            // row does not stop a file-tree row for the same key.
            // Contexts compare as the keymap reads them, so an existing
            // `filetree` or ` Editor ` row is the same scope as an imported
            // `file_tree` or `editor` one and keeps winning.
            let bound: Vec<(String, Option<WhenScope>)> = rows
                .iter()
                .filter_map(|r| {
                    let key = r.get("key").and_then(Value::as_str)?;
                    let when = r.get("when").and_then(Value::as_str).map(WhenScope::of);
                    Some((key.to_string(), when))
                })
                .collect();
            let mut changed = false;
            for (key, command, when) in &report.keybindings {
                let scope = when.as_deref().map(WhenScope::of);
                if bound.iter().any(|(k, w)| k == key && *w == scope) {
                    report
                        .conflicts
                        .push(format!("keybindings.json {key}: already bound, left alone"));
                    continue;
                }
                let mut row = Map::new();
                row.insert(String::from("key"), Value::from(key.clone()));
                row.insert(String::from("command"), Value::from(command.clone()));
                if let Some(when) = when {
                    row.insert(String::from("when"), Value::from(when.clone()));
                }
                rows.push(Value::Object(row));
                changed = true;
            }
            if changed && !wrong_shape {
                write_json(&path, &Value::Array(rows))?;
                written.push(path);
            }
        }
    }

    if !report.snippets.is_empty() {
        let path = dir.join("snippets.json");
        if carries_jsonc_extras(&path) {
            report.refusals.push(String::from(
                "snippets.json: left untouched, because rewriting it would drop its comments or hand formatting. Add the entries above by hand.",
            ));
        } else {
            let (doc, unusable) = read_or_refuse(&path, report);
            wrong_shape = unusable;
            let mut existing: Map<String, Value> = match doc {
                Some(Value::Object(m)) => m,
                Some(_) => {
                    report.refusals.push(String::from(
                        "snippets.json is not a JSON object, so it was left untouched",
                    ));
                    wrong_shape = true;
                    Map::new()
                }
                None => Map::new(),
            };
            let mut changed = false;
            for (name, entry) in &report.snippets {
                if existing.contains_key(name) {
                    report.conflicts.push(format!(
                        "snippets.json {name:?}: already defined, left alone"
                    ));
                    continue;
                }
                existing.insert(name.clone(), entry.clone());
                changed = true;
            }
            if changed && !wrong_shape {
                write_json(&path, &Value::Object(existing))?;
                written.push(path);
            }
        }
    }

    report.conflicts.sort();
    report.refusals.sort();
    Ok(written)
}

fn write_json(path: &Path, value: &Value) -> Result<()> {
    let text = serde_json::to_string_pretty(value)?;
    std::fs::write(path, format!("{text}\n")).with_context(|| format!("writing {}", path.display()))
}

/// A keybinding's `when` as the keymap resolves it: a known context
/// whatever its spelling, else the raw text.
#[derive(Debug, PartialEq, Eq)]
enum WhenScope {
    Known(crate::keymap::MouseContext),
    Other(String),
}

impl WhenScope {
    fn of(when: &str) -> Self {
        crate::keymap::MouseContext::parse(when)
            .map_or_else(|| Self::Other(when.to_string()), Self::Known)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Build a VS Code extensions directory holding one colour theme.
    fn fixture_extensions(root: &Path, label: &str) -> PathBuf {
        let ext = root.join("extensions").join("acme.fixture-theme-1.2.0");
        std::fs::create_dir_all(ext.join("themes")).unwrap();
        std::fs::write(
            ext.join("package.json"),
            format!(
                r#"{{ "name": "fixture-theme", "contributes": {{ "themes": [
                    {{ "label": "{label}", "uiTheme": "vs-dark", "path": "./themes/fixture.json" }}
                ] }} }}"#
            ),
        )
        .unwrap();
        std::fs::write(
            ext.join("themes").join("fixture.json"),
            format!(
                r##"{{ "name": "{label}", "type": "dark", "colors": {{ "editor.background": "#101820" }} }}"##
            ),
        )
        .unwrap();
        root.join("extensions")
    }

    /// #1436: import `rows` as a VS Code profile into an empty croft config
    /// directory, returning the rows written to croft's keybindings.json and
    /// the rows reported as not carried over.
    fn import_keybinding_rows(rows: &str) -> (Vec<Value>, Vec<String>) {
        let profile = tempfile::TempDir::new().unwrap();
        std::fs::write(profile.path().join("keybindings.json"), rows).unwrap();
        let mut report = scan_profile(profile.path()).expect("the profile scans");
        let out = tempfile::TempDir::new().unwrap();
        apply_into(out.path(), &mut report).expect("apply runs");
        let written = std::fs::read_to_string(out.path().join("keybindings.json"))
            .unwrap_or_else(|_| String::from("[]"));
        let rows: Vec<Value> = serde_json::from_str(&written).unwrap();
        (rows, report.dropped_keybindings)
    }

    /// Every croft key in `SETTINGS` (+ `auto_save*`) must be a real `Prefs`
    /// field, and every target in `COMMANDS` must be a real caret-driven croft
    /// command (never a `mouse_*` pointer command).
    #[test]
    fn mapped_settings_and_commands_match_real_croft_targets() {
        let defaults =
            serde_json::to_value(crate::prefs::Prefs::default()).expect("Prefs serialises");
        let known = defaults.as_object().expect("Prefs is a JSON object");
        let mut emitted: Vec<&str> = SETTINGS.iter().map(|m| m.croft).collect();
        emitted.push("auto_save");
        emitted.push("auto_save_on_focus_change");
        for key in emitted {
            assert!(
                known.contains_key(key),
                "{key} is not a field of Prefs, so croft would ignore it"
            );
        }

        for (vscode, croft) in COMMANDS {
            assert!(
                crate::command_registry::Command::from_id(croft).is_some(),
                "{vscode} maps to {croft}, which is not a croft command id"
            );
            assert!(
                !croft.starts_with("mouse_"),
                "{vscode} maps to pointer-driven command {croft}"
            );
        }
    }

    /// docs/SETTINGS.md's `.vscode/settings.json` table names exactly the
    /// VS Code keys this table maps to a setting a workspace may set, with
    /// `files.autoSave`, which is mapped on its own (#2062 settings card
    /// step 3). It had left out `editor.defaultFormatter` and
    /// `debug.inlineValues`.
    #[test]
    fn the_docs_vscode_table_lists_the_keys_a_workspace_maps() {
        let doc = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/SETTINGS.md"),
        )
        .unwrap();
        let start = doc
            .find("| VS Code | croft |")
            .expect("docs/SETTINGS.md has the VS Code table");
        let documented: std::collections::BTreeSet<&str> = doc[start..]
            .lines()
            .skip(2)
            .take_while(|l| l.starts_with('|'))
            .filter_map(|l| l.split('`').nth(1))
            .map(|k| k.split(':').next().unwrap_or(k))
            .collect();
        let mut mapped: std::collections::BTreeSet<&str> = SETTINGS
            .iter()
            .filter(|m| crate::settings_table::workspace_may_set(m.croft))
            .map(|m| m.vscode)
            .collect();
        mapped.insert("files.autoSave");
        assert_eq!(documented, mapped);
    }

    /// #946: import the simple wrap modes and merge the minimap flag
    /// without overwriting existing layout settings or an explicit choice.
    #[test]
    fn imports_wrap_and_minimap_into_an_existing_layout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.json");
        std::fs::write(&path, r#"{"layout":{"status_bar":false}}"#).unwrap();
        let mut report = Report::default();
        convert_settings(
            &json!({
                "editor.wordWrap":"on",
                "[markdown]":{"editor.wordWrap":"off"},
                "editor.minimap.enabled":false,
            }),
            &mut report,
        );
        assert!(report.unmapped_settings.is_empty());
        apply_into(dir.path(), &mut report).unwrap();
        let prefs = crate::prefs::Prefs::load(&path).unwrap();
        assert_eq!(prefs.word_wrap, crate::prefs::WordWrap::On);
        assert_eq!(
            prefs.languages["markdown"].word_wrap,
            Some(crate::prefs::WordWrap::Off)
        );
        assert!(!prefs.layout.minimap && !prefs.layout.status_bar);

        let mut other = Report::default();
        convert_settings(
            &json!({"editor.minimap.enabled":true,"editor.wordWrap":"bounded"}),
            &mut other,
        );
        assert!(
            other
                .unmapped_settings
                .iter()
                .any(|s| s.contains("bounded"))
        );
        apply_into(dir.path(), &mut other).unwrap();
        assert!(other.conflicts.iter().any(|s| s.contains("layout.minimap")));
        assert!(!crate::prefs::Prefs::load(&path).unwrap().layout.minimap);
    }

    /// #1010, #1400, #1432, #1524: scalar/negated/list setting conversions
    /// land on their croft prefs (including rulers, preview, debug save, and
    /// encodings), unmapped keys are listed, and workspace allowlist scope
    /// matches between importer and workspace layer.
    #[test]
    fn settings_mapping_conversions_and_unmapped_reporting() {
        let doc = json!({
            "editor.formatOnSave": true,
            "editor.bracketPairColorization.enabled": false,
            "editor.autoClosingBrackets": "never",
            "editor.renderWhitespace": "all",
            "explorer.compactFolders": false,
            "terminal.integrated.scrollback": 20000,
            "workbench.editor.enablePreviewFromQuickOpen": true,
            "editor.rulers": [80, { "column": 100, "color": "#ff0000" }, "wide", -4, 0, 70000],
            "files.encoding": "shiftjis",
            "editor.fontFamily": "Fira Code",
            "workbench.iconTheme": "material-icon-theme"
        });
        let mut report = Report::default();
        convert_settings(&doc, &mut report);

        assert_eq!(report.settings["format_on_save"], json!(true));
        assert_eq!(report.settings["disable_compact_folders"], json!(true));
        assert_eq!(report.settings["disable_bracket_colors"], json!(true));
        assert_eq!(report.settings["disable_auto_close_pairs"], json!(true));
        assert_eq!(report.settings["render_whitespace"], json!("all"));
        assert_eq!(report.settings["terminal_scrollback"], json!(20000));
        assert_eq!(report.settings["quick_open_preview"], json!(true));
        assert_eq!(report.settings["rulers"], json!([80, 100]));
        assert_eq!(report.settings["files_encoding"], json!("shiftjis"));
        let prefs: crate::prefs::Prefs =
            serde_json::from_value(Value::Object(report.settings.clone().into_iter().collect()))
                .unwrap();
        assert_eq!(prefs.rulers, vec![80, 100]);
        assert!(
            report
                .unmapped_settings
                .contains(&String::from("editor.fontFamily"))
        );
        assert!(
            report
                .unmapped_settings
                .contains(&String::from("workbench.iconTheme"))
        );

        // `debug.saveBeforeStart` (#1400), `quick_open_preview: false`, and unknown encoding (#1432).
        for (input, expected) in [
            (json!("none"), Some(json!(true))),
            (json!("allEditorsInActiveGroup"), Some(json!(false))),
            (json!("nonUntitledEditorsInActiveGroup"), Some(json!(false))),
            (json!(3), None),
        ] {
            let (mapped, _, _) = map_settings(
                json!({ "debug.saveBeforeStart": input })
                    .as_object()
                    .unwrap(),
            );
            assert_eq!(
                mapped.get("disable_save_before_debug"),
                expected.as_ref(),
                "debug.saveBeforeStart={input}"
            );
        }
        let (off_preview, _, _) = map_settings(
            json!({ "workbench.editor.enablePreviewFromQuickOpen": false })
                .as_object()
                .unwrap(),
        );
        assert_eq!(off_preview["quick_open_preview"], json!(false));

        let mut bad_enc = Report::default();
        convert_settings(&json!({ "files.encoding": "utf7" }), &mut bad_enc);
        assert_eq!(bad_enc.settings.get("files_encoding"), None);
        assert!(
            bad_enc
                .unmapped_settings
                .iter()
                .any(|k| k.starts_with("files.encoding")),
            "{:?}",
            bad_enc.unmapped_settings
        );

        // Workspace allowlist agreement between importer and workspace layer.
        for key in [
            "auto_save_on_focus_change",
            "format_on_save",
            "render_whitespace",
            "quick_open_preview",
            "word_based_suggestions",
        ] {
            assert!(
                crate::settings_table::workspace_may_set(key),
                "{key} should reach a workspace layer"
            );
        }
        assert!(!crate::settings_table::workspace_may_set(
            "terminal_scrollback"
        ));
    }

    /// #1566, #1576: enum-mode converters (`files.autoSave`,
    /// `editor.renderWhitespace`, `editor.wordBasedSuggestions`,
    /// `editor.lineNumbers`) map valid modes (round-tripping whitespace through
    /// `WhitespaceMode`) and reject unrecognised values.
    #[test]
    fn settings_enum_modes_round_trip_and_auto_save_modes() {
        use crate::widgets::editor::WhitespaceMode;

        for (mode, delay, focus) in [
            ("afterDelay", true, false),
            ("onFocusChange", false, true),
            ("onWindowChange", false, true),
            ("off", false, false),
        ] {
            let mut report = Report::default();
            convert_settings(&json!({ "files.autoSave": mode }), &mut report);
            assert_eq!(report.settings["auto_save"], json!(delay), "{mode}");
            assert_eq!(
                report.settings["auto_save_on_focus_change"],
                json!(focus),
                "{mode}"
            );
        }
        let mut bad_auto = Report::default();
        convert_settings(&json!({ "files.autoSave": "afterDelayy" }), &mut bad_auto);
        assert!(!bad_auto.settings.contains_key("auto_save"));
        assert!(!bad_auto.unmapped_settings.is_empty());

        for (vscode, expected, warns) in [
            ("none", "none", false),
            ("all", "all", false),
            ("selection", "selection", false),
            ("boundary", "none", true),
            ("trailing", "none", true),
        ] {
            let mut report = Report::default();
            convert_settings(&json!({ "editor.renderWhitespace": vscode }), &mut report);
            let stored = report.settings["render_whitespace"].as_str().unwrap();
            assert_eq!(stored, expected, "whitespace: {vscode}");
            assert_eq!(
                WhitespaceMode::from_pref(stored).pref_id(),
                stored,
                "{stored:?} must survive WhitespaceMode::from_pref"
            );
            assert_eq!(
                !report.warnings.is_empty(),
                warns,
                "whitespace warn: {vscode}"
            );
        }

        for (vscode, croft) in [
            (json!("off"), Some(json!("off"))),
            (json!("currentDocument"), Some(json!("currentDocument"))),
            (json!("matchingDocuments"), Some(json!("matchingDocuments"))),
            (json!("allDocuments"), Some(json!("allDocuments"))),
            (json!(true), Some(json!("matchingDocuments"))),
            (json!(false), Some(json!("off"))),
            (json!("everywhere"), None),
        ] {
            let mut report = Report::default();
            convert_settings(
                &json!({ "editor.wordBasedSuggestions": vscode }),
                &mut report,
            );
            assert_eq!(
                report.settings.get("word_based_suggestions"),
                croft.as_ref(),
                "wordBasedSuggestions={vscode}"
            );
        }

        for mode in ["on", "off", "relative", "interval"] {
            let (settings, unmapped, _) =
                map_settings(json!({ "editor.lineNumbers": mode }).as_object().unwrap());
            assert_eq!(settings["line_numbers"], json!(mode));
            assert!(unmapped.is_empty());
        }
        let (bad_ln, bad_ln_unmapped, _) = map_settings(
            json!({ "editor.lineNumbers": "sideways" })
                .as_object()
                .unwrap(),
        );
        assert!(bad_ln.is_empty());
        assert_eq!(bad_ln_unmapped.len(), 1, "{bad_ln_unmapped:?}");
    }

    /// #1574: `files.associations` normalises known language ids into
    /// `files_associations`, drops and reports unknown languages, and omits the
    /// key when nothing known remains.
    #[test]
    fn files_associations_normalise_known_languages_and_report_unknown() {
        let mut report = Report::default();
        convert_settings(
            &json!({
                "files.associations": {
                    "*.tpl": "html",
                    "*.json5": "jsonc",
                    "**/templates/*.txt": "jinja",
                    "*.log": "plaintext"
                }
            }),
            &mut report,
        );
        assert_eq!(
            report.settings["files_associations"],
            json!({ "*.tpl": "html", "*.json5": "json", "*.log": "plaintext" })
        );
        let parsed: crate::prefs::Prefs =
            serde_json::from_value(Value::Object(report.settings.clone().into_iter().collect()))
                .unwrap();
        assert_eq!(parsed.files_associations["*.tpl"], "html");
        assert_eq!(
            report.unmapped_settings,
            vec![String::from(
                "files.associations **/templates/*.txt (croft has no language \"jinja\")"
            )]
        );

        let mut none_known = Report::default();
        convert_settings(
            &json!({ "files.associations": { "*.j2": "jinja" } }),
            &mut none_known,
        );
        assert!(!none_known.settings.contains_key("files_associations"));
        assert_eq!(
            none_known.unmapped_settings,
            vec![String::from(
                "files.associations *.j2 (croft has no language \"jinja\")"
            )]
        );
    }

    /// #1345, #1479, #1494: `files.exclude` / `search.exclude` keep `true`
    /// globs, emit `false` as `!glob` removals, skip `when` objects and
    /// leading-`/` globs, anchor bare globs at root, escape literal `!` globs,
    /// and report non-object values without mapping them.
    #[test]
    fn exclude_settings_anchor_escape_negate_and_reject_malformed() {
        let mut basic = Report::default();
        convert_settings(
            &json!({
                "files.exclude": {
                    "**/generated": true,
                    "**/keep": false,
                    "**/*.js": { "when": "$(basename).ts" }
                },
                "search.exclude": { "**/tests/fixtures": true }
            }),
            &mut basic,
        );
        assert_eq!(
            basic.settings["files_exclude"],
            json!(["**/generated", "!**/keep"])
        );
        assert_eq!(
            basic.settings["search_exclude"],
            json!(["**/tests/fixtures"])
        );

        let mut bangs = Report::default();
        convert_settings(
            &json!({
                "files.exclude": { "!keep/out": true, "!drafts/old": false, "!bare": true }
            }),
            &mut bangs,
        );
        assert_eq!(
            bangs.settings["files_exclude"],
            json!(["/!bare", "!\\!drafts/old", "\\!keep/out"])
        );

        let mut anchored = Report::default();
        convert_settings(
            &json!({
                "files.exclude": {
                    "build": true,
                    "*.log": true,
                    "**/node_modules": true,
                    "src/gen": true,
                    "/dist": true
                },
                "search.exclude": { "coverage": true }
            }),
            &mut anchored,
        );
        let mut files: Vec<String> =
            serde_json::from_value(anchored.settings["files_exclude"].clone()).unwrap();
        files.sort();
        assert_eq!(
            files,
            vec!["**/node_modules", "/*.log", "/build", "src/gen"]
        );
        assert_eq!(anchored.settings["search_exclude"], json!(["/coverage"]));

        let mut bad = Report::default();
        convert_settings(&json!({ "files.exclude": "**/generated" }), &mut bad);
        assert!(!bad.settings.contains_key("files_exclude"));
        assert!(
            bad.unmapped_settings
                .iter()
                .any(|k| k.starts_with("files.exclude")),
            "{:?}",
            bad.unmapped_settings
        );
    }

    /// #1440, #1499: `[lang]` and `[lang1][lang2]` blocks map per-language
    /// editor keys and formatters, list unsupported or global-only keys with
    /// their block prefix, and leave malformed block keys unmapped.
    #[test]
    fn language_blocks_map_editor_keys_formatters_and_reject_malformed() {
        let mut report = Report::default();
        convert_settings(
            &json!({
                "editor.defaultFormatter": "esbenp.prettier-vscode",
                "[python]": {
                    "editor.formatOnSave": true,
                    "editor.defaultFormatter": "charliermarshall.ruff",
                    "editor.rulers": [88],
                    "editor.tabSize": 4,
                    "editor.fontSize": 14
                },
                "[javascript][typescript]": { "editor.renderWhitespace": "all" },
                "[markdown]": { "editor.inlayHints.enabled": "off", "terminal.integrated.scrollback": 5 },
                "[c]": { "files.autoSave": "afterDelay" },
                "[go]": { "editor.tabSize": 8 }
            }),
            &mut report,
        );
        assert_eq!(
            report.settings["default_formatter"],
            json!("esbenp.prettier-vscode")
        );
        assert_eq!(
            report.settings["languages"],
            json!({
                "python": { "format_on_save": true, "tab_size": 4 },
                "go": { "tab_size": 8 },
                "javascript": { "render_whitespace": "all" },
                "typescript": { "render_whitespace": "all" },
                "markdown": { "disable_inlay_hints": true }
            })
        );
        assert_eq!(
            report.settings["language_formatters"],
            json!({ "python": "charliermarshall.ruff" })
        );
        assert!(!report.settings.contains_key("format_on_save"));
        assert!(!report.settings.contains_key("terminal_scrollback"));
        let unmapped = &report.unmapped_settings;
        assert!(
            !unmapped
                .iter()
                .any(|u| u.contains("editor.defaultFormatter")),
            "{unmapped:?}"
        );
        for want in [
            "[python] editor.rulers (croft has rulers only for every language)",
            "[python] editor.fontSize",
            "[markdown] terminal.integrated.scrollback (croft has terminal_scrollback only for every language)",
            "[c] files.autoSave (croft has auto_save only for every language)",
        ] {
            assert!(
                unmapped.contains(&String::from(want)),
                "{want} not in {unmapped:?}"
            );
        }
        assert!(!unmapped.iter().any(|u| u == "[python]"), "{unmapped:?}");

        let mut malformed = Report::default();
        convert_settings(
            &json!({ "[]": { "editor.formatOnSave": true }, "[go]": true, "[a]b]": {} }),
            &mut malformed,
        );
        assert!(!malformed.settings.contains_key("languages"));
        assert!(malformed.unmapped_settings.contains(&String::from("[]")));
        assert!(malformed.unmapped_settings.contains(&String::from("[a]b]")));
        assert!(
            malformed
                .unmapped_settings
                .iter()
                .any(|u| u.starts_with("[go] (not an object")),
            "{:?}",
            malformed.unmapped_settings
        );
    }

    /// #1440: importing language blocks into a config.json that has some
    /// adds the missing settings and keeps the ones already there.
    #[test]
    fn imported_language_blocks_merge_into_existing_ones() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{ "languages": { "python": { "format_on_save": false } } }"#,
        )
        .unwrap();
        let mut report = Report::default();
        convert_settings(
            &json!({
                "[python]": { "editor.formatOnSave": true, "editor.formatOnType": true },
                "[go]": { "editor.formatOnSave": true }
            }),
            &mut report,
        );
        apply_into(dir.path(), &mut report).expect("apply runs");

        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("config.json")).unwrap())
                .unwrap();
        assert_eq!(
            written["languages"],
            json!({
                "python": { "format_on_save": false, "format_on_type": true },
                "go": { "format_on_save": true }
            })
        );
        assert!(
            report.conflicts.contains(&String::from(
                "config.json languages.python.format_on_save: kept false, VS Code had true"
            )),
            "{:?}",
            report.conflicts
        );
    }

    /// Keybinding conversion drops chord sequences, `-` unbindings, and
    /// unknown commands with clear reasons, and every written row loads in
    /// `Keymap::resolve` without warnings.
    #[test]
    fn keybindings_drop_sequences_unbinds_unknowns_and_load_in_keymap() {
        let doc = json!([
            { "key": "ctrl+shift+p", "command": "workbench.action.quickOpen" },
            { "key": "f12", "command": "workbench.action.tasks.build" },
            { "key": "ctrl+k z", "command": "workbench.action.toggleZenMode" },
            { "key": "ctrl+alt+q", "command": "some.extension.command" },
            { "key": "ctrl+b", "command": "-workbench.action.toggleSidebarVisibility" }
        ]);
        let mut report = Report::default();
        convert_keybindings(&doc, &mut report);

        assert_eq!(
            report.keybindings,
            vec![
                (
                    String::from("ctrl+shift+p"),
                    String::from("quick_open"),
                    None
                ),
                (String::from("f12"), String::from("run_build_task"), None),
            ]
        );
        assert_eq!(
            report.dropped_keybindings.len(),
            3,
            "{:?}",
            report.dropped_keybindings
        );
        for needle in ["ctrl+k z", "some.extension.command", "unbinding"] {
            assert!(
                report
                    .dropped_keybindings
                    .iter()
                    .any(|d| d.contains(needle)),
                "expected {needle:?} in {:?}",
                report.dropped_keybindings
            );
        }

        let rows: Vec<Value> = report
            .keybindings
            .iter()
            .map(|(key, command, _)| json!({ "key": key, "command": command }))
            .collect();
        let (_keymap, warnings) =
            crate::keymap::Keymap::resolve(&serde_json::to_string(&Value::Array(rows)).unwrap());
        assert!(
            warnings.is_empty(),
            "croft rejected written rows: {warnings:?}"
        );
    }

    /// #852, #916, #1212, #1285, #1292, #1518, #1535, #1558, #1560, #1562,
    /// #1565, #1570, #1571, #1573, #1577, #1580: VS Code command ids map to
    /// their croft equivalents, load cleanly in `Keymap::resolve`, and drop
    /// commands croft lacks.
    #[test]
    fn keybinding_command_table_mappings_import_and_load_cleanly() {
        let assert_batch = |label: &str, pairs: &[(&str, &str, &str)]| {
            let doc = Value::Array(
                pairs
                    .iter()
                    .map(|(key, vscode, _)| json!({ "key": key, "command": vscode }))
                    .collect(),
            );
            let mut report = Report::default();
            convert_keybindings(&doc, &mut report);
            assert!(
                report.dropped_keybindings.is_empty(),
                "{label}: dropped {:?}",
                report.dropped_keybindings
            );
            let mut expected: Vec<(String, String, Option<String>)> = pairs
                .iter()
                .map(|(key, _, croft)| (key.to_string(), croft.to_string(), None))
                .collect();
            expected.sort();
            assert_eq!(report.keybindings, expected, "{label}");
            let rows: Vec<Value> = report
                .keybindings
                .iter()
                .map(|(key, command, _)| json!({ "key": key, "command": command }))
                .collect();
            let (_keymap, warnings) = crate::keymap::Keymap::resolve(
                &serde_json::to_string(&Value::Array(rows)).unwrap(),
            );
            assert!(warnings.is_empty(), "{label}: keymap warnings {warnings:?}");
        };

        assert_batch(
            "lsp navigation, rename, hover, peek (#1212, #1518)",
            &[
                (
                    "ctrl+alt+a",
                    "editor.action.revealDefinition",
                    "go_to_definition",
                ),
                (
                    "ctrl+alt+b",
                    "editor.action.goToReferences",
                    "go_to_references",
                ),
                (
                    "ctrl+alt+c",
                    "editor.action.revealDeclaration",
                    "go_to_declaration",
                ),
                (
                    "ctrl+alt+d",
                    "editor.action.goToTypeDefinition",
                    "go_to_type_definition",
                ),
                (
                    "ctrl+alt+e",
                    "editor.action.goToImplementation",
                    "go_to_implementations",
                ),
                ("ctrl+alt+f", "editor.action.rename", "rename_symbol"),
                ("ctrl+alt+h", "editor.action.showHover", "show_hover"),
                (
                    "ctrl+alt+p",
                    "editor.action.peekDefinition",
                    "peek_definition",
                ),
            ],
        );
        assert_batch(
            "editor tabs & move editor (#852, #1565)",
            &[
                (
                    "ctrl+alt+1",
                    "workbench.action.closeOtherEditors",
                    "close_other_editors",
                ),
                (
                    "ctrl+alt+2",
                    "workbench.action.closeEditorsToTheRight",
                    "close_editors_to_the_right",
                ),
                (
                    "ctrl+alt+3",
                    "workbench.action.closeUnmodifiedEditors",
                    "close_saved_editors",
                ),
                (
                    "ctrl+alt+4",
                    "workbench.action.closeAllEditors",
                    "close_all_editors",
                ),
                ("ctrl+alt+5", "workbench.action.pinEditor", "pin_editor"),
                ("ctrl+alt+6", "workbench.action.unpinEditor", "unpin_editor"),
                ("ctrl+alt+7", "workbench.action.keepEditor", "keep_editor"),
                (
                    "ctrl+shift+pageup",
                    "workbench.action.moveEditorLeftInGroup",
                    "move_editor_left_in_group",
                ),
                (
                    "ctrl+shift+pagedown",
                    "workbench.action.moveEditorRightInGroup",
                    "move_editor_right_in_group",
                ),
                (
                    "ctrl+alt+right",
                    "workbench.action.moveEditorToNextGroup",
                    "move_editor_to_next_group",
                ),
                (
                    "ctrl+alt+left",
                    "workbench.action.moveEditorToPreviousGroup",
                    "move_editor_to_previous_group",
                ),
            ],
        );
        assert_batch(
            "editor, file, column selection (#916, #1285, #1560, #1580)",
            &[
                ("alt+w", "editor.action.toggleWordWrap", "toggle_word_wrap"),
                (
                    "ctrl+alt+m",
                    "editor.action.toggleMinimap",
                    "toggle_minimap",
                ),
                ("ctrl+d", "editor.action.copyLinesUpAction", "copy_line_up"),
                (
                    "ctrl+shift+d",
                    "editor.action.copyLinesDownAction",
                    "copy_line_down",
                ),
                (
                    "shift+f12",
                    "editor.action.referenceSearch.trigger",
                    "peek_references",
                ),
                (
                    "shift+alt+h",
                    "editor.showCallHierarchy",
                    "show_incoming_calls",
                ),
                (
                    "ctrl+space",
                    "editor.action.triggerSuggest",
                    "trigger_suggest",
                ),
                (
                    "ctrl+shift+space",
                    "editor.action.triggerParameterHints",
                    "trigger_parameter_hints",
                ),
                (
                    "ctrl+shift+alt+down",
                    "cursorColumnSelectDown",
                    "column_select_down",
                ),
                (
                    "ctrl+shift+alt+pagedown",
                    "cursorColumnSelectPageDown",
                    "column_select_page_down",
                ),
                (
                    "ctrl+alt+c",
                    "editor.action.toggleColumnSelection",
                    "toggle_column_selection",
                ),
                ("ctrl+alt+s", "workbench.action.files.saveAs", "save_as"),
                ("ctrl+alt+r", "workbench.action.files.revert", "revert_file"),
                (
                    "ctrl+alt+n",
                    "workbench.action.files.newUntitledFile",
                    "new_untitled_file",
                ),
            ],
        );
        assert_batch(
            "terminal & testing (#1292, #1535, #1562)",
            &[
                (
                    "ctrl+alt+k",
                    "workbench.action.terminal.clear",
                    "terminal_clear",
                ),
                (
                    "ctrl+alt+r",
                    "workbench.action.terminal.rename",
                    "terminal_rename",
                ),
                (
                    "ctrl+alt+x",
                    "workbench.action.terminal.kill",
                    "terminal_kill",
                ),
                (
                    "ctrl+alt+s",
                    "workbench.action.terminal.split",
                    "terminal_split",
                ),
                (
                    "ctrl+alt+p",
                    "workbench.action.terminal.newWithProfile",
                    "terminal_new_with_profile",
                ),
                (
                    "ctrl+alt+enter",
                    "workbench.action.terminal.runSelectedText",
                    "run_selected_text",
                ),
                ("ctrl+alt+a", "testing.runAll", "testing_run_all"),
                ("ctrl+alt+f", "testing.runCurrentFile", "testing_run_file"),
                (
                    "ctrl+alt+e",
                    "testing.reRunFailTests",
                    "testing_rerun_failed",
                ),
                ("ctrl+alt+l", "testing.reRunLastRun", "testing_rerun_last"),
            ],
        );
        assert_batch(
            "transforms, insert line, selection (#1558, #1570, #1571, #1573, #1577)",
            &[
                (
                    "ctrl+alt+s",
                    "editor.action.transformToSnakecase",
                    "transform_snake",
                ),
                (
                    "ctrl+alt+c",
                    "editor.action.transformToCamelcase",
                    "transform_camel",
                ),
                (
                    "ctrl+alt+k",
                    "editor.action.transformToKebabcase",
                    "transform_kebab",
                ),
                (
                    "ctrl+alt+p",
                    "editor.action.transformToPascalcase",
                    "transform_pascal",
                ),
                (
                    "ctrl+enter",
                    "editor.action.insertLineAfter",
                    "insert_line_below",
                ),
                (
                    "ctrl+shift+enter",
                    "editor.action.insertLineBefore",
                    "insert_line_above",
                ),
                (
                    "ctrl+alt+l",
                    "editor.action.selectHighlights",
                    "select_all_occurrences",
                ),
                (
                    "ctrl+alt+e",
                    "editor.action.insertCursorAtEndOfEachLineSelected",
                    "add_cursors_to_line_ends",
                ),
                (
                    "ctrl+alt+i",
                    "toggleFindInSelection",
                    "toggle_find_in_selection",
                ),
                ("ctrl+alt+x", "expandLineSelection", "expand_line_selection"),
            ],
        );

        // Commands croft lacks are dropped and reported.
        let mut dropped = Report::default();
        convert_keybindings(
            &json!([
                { "key": "ctrl+alt+z", "command": "workbench.action.terminal.sizeToContentWidth" },
                { "key": "ctrl+alt+enter", "command": "editor.action.insertLineAround" }
            ]),
            &mut dropped,
        );
        assert!(dropped.keybindings.is_empty());
        assert_eq!(
            dropped.dropped_keybindings.len(),
            2,
            "{:?}",
            dropped.dropped_keybindings
        );
    }

    /// #1436: editor/explorer `when` rows import with croft contexts and load
    /// cleanly, one key keeps separate rows per context, unscoped/`""` rows
    /// let the later row win, and terminal/compound `when` rows are dropped.
    #[test]
    fn keybinding_when_contexts_import_drop_and_keep_per_context_rows() {
        let (scoped, dropped) = import_keybinding_rows(
            r#"[
                { "key": "ctrl+j", "command": "editor.action.joinLines", "when": "editorTextFocus" },
                { "key": "ctrl+j", "command": "workbench.action.quickOpen", "when": "filesExplorerFocus" },
                { "key": "ctrl+alt+j", "command": "editor.action.joinLines", "when": "editorFocus" },
                { "key": "ctrl+alt+o", "command": "workbench.action.quickOpen", "when": "  explorerViewletFocus " }
            ]"#,
        );
        assert!(dropped.is_empty(), "{dropped:?}");
        assert_eq!(scoped.len(), 4, "{scoped:?}");
        assert!(scoped.iter().any(|r| r["key"] == "ctrl+j"
            && r["command"] == "join_lines"
            && r["when"] == "editor"));
        assert!(scoped.iter().any(|r| r["key"] == "ctrl+j"
            && r["command"] == "quick_open"
            && r["when"] == "file_tree"));
        assert!(
            scoped
                .iter()
                .any(|r| r["key"] == "ctrl+alt+j" && r["when"] == "editor")
        );
        assert!(
            scoped
                .iter()
                .any(|r| r["key"] == "ctrl+alt+o" && r["when"] == "file_tree")
        );
        let (_keymap, warnings) =
            crate::keymap::Keymap::resolve(&serde_json::to_string(&scoped).unwrap());
        assert!(warnings.is_empty(), "{warnings:?}");

        let (refused, refused_dropped) = import_keybinding_rows(
            r#"[
                { "key": "ctrl+n", "command": "workbench.action.terminal.new", "when": "terminalFocus" },
                { "key": "ctrl+k", "command": "editor.action.joinLines", "when": "editorTextFocus && editorLangId == python" },
                { "key": "ctrl+l", "command": "editor.action.joinLines", "when": "!terminalFocus" }
            ]"#,
        );
        assert!(refused.is_empty(), "{refused:?}");
        assert_eq!(refused_dropped.len(), 3, "{refused_dropped:?}");
        let reason = |key: &str| {
            refused_dropped
                .iter()
                .find(|d| d.starts_with(&format!("{key}:")))
                .unwrap_or_else(|| panic!("{key} missing in {refused_dropped:?}"))
        };
        assert!(reason("ctrl+n").contains("croft does not apply user chords inside the terminal"));
        assert!(reason("ctrl+k").contains("editorLangId == python"));
        assert!(reason("ctrl+l").contains("!terminalFocus"));

        let (unscoped, unscoped_dropped) = import_keybinding_rows(
            r#"[
                { "key": "ctrl+alt+j", "command": "editor.action.joinLines" },
                { "key": "ctrl+alt+j", "command": "workbench.action.quickOpen" },
                { "key": "ctrl+alt+k", "command": "workbench.action.quickOpen", "when": "" }
            ]"#,
        );
        assert!(unscoped_dropped.is_empty(), "{unscoped_dropped:?}");
        assert_eq!(
            unscoped,
            vec![
                json!({ "key": "ctrl+alt+j", "command": "quick_open" }),
                json!({ "key": "ctrl+alt+k", "command": "quick_open" }),
            ]
        );
    }

    /// #1436: an existing croft row whose `when` is another spelling of the
    /// imported context (`filetree`, ` Editor `) is the same binding, so it
    /// is left alone rather than shadowed by an appended imported row.
    #[test]
    fn an_existing_row_in_another_spelling_of_the_context_keeps_winning() {
        let profile = tempfile::TempDir::new().unwrap();
        std::fs::write(
            profile.path().join("keybindings.json"),
            r#"[
                { "key": "ctrl+j", "command": "editor.action.joinLines", "when": "editorTextFocus" },
                { "key": "ctrl+alt+p", "command": "workbench.action.quickOpen", "when": "filesExplorerFocus" },
                { "key": "ctrl+alt+t", "command": "workbench.action.quickOpen", "when": "filesExplorerFocus" }
            ]"#,
        )
        .unwrap();
        let out = tempfile::TempDir::new().unwrap();
        let existing = json!([
            { "key": "ctrl+j", "command": "save", "when": " Editor " },
            { "key": "ctrl+alt+p", "command": "save", "when": "filetree" },
            { "key": "ctrl+alt+t", "command": "save", "when": "terminal" }
        ]);
        std::fs::write(
            out.path().join("keybindings.json"),
            serde_json::to_string(&existing).unwrap(),
        )
        .unwrap();
        let mut report = scan_profile(profile.path()).expect("the profile scans");
        apply_into(out.path(), &mut report).expect("apply runs");
        let rows: Vec<Value> = serde_json::from_str(
            &std::fs::read_to_string(out.path().join("keybindings.json")).unwrap(),
        )
        .unwrap();
        for key in ["ctrl+j", "ctrl+alt+p"] {
            assert_eq!(
                rows.iter().filter(|r| r["key"] == key).count(),
                1,
                "{key} keeps only the existing row: {rows:?}"
            );
        }
        assert!(
            rows.iter()
                .any(|r| r["key"] == "ctrl+alt+t" && r["when"] == "file_tree"),
            "a different context is still imported: {rows:?}"
        );
    }

    /// `apply_into` leaves commented, wrong-shaped, and unparsable files
    /// byte-for-byte untouched with per-file refusals while still writing the
    /// remaining healthy config files.
    #[test]
    fn apply_refuses_commented_wrong_shaped_and_unparsable_files_per_file() {
        let sample_report = || {
            let mut r = Report::default();
            r.settings
                .insert(String::from("format_on_save"), json!(true));
            r.keybindings.push((
                String::from("ctrl+shift+p"),
                String::from("quick_open"),
                None,
            ));
            r.snippets
                .insert(String::from("S"), json!({ "prefix": "s", "body": "x" }));
            r
        };

        // 1. Commented file (`keymap::TEMPLATE`) is untouched while uncommented files write.
        let dir1 = tempfile::TempDir::new().unwrap();
        let kb = dir1.path().join("keybindings.json");
        std::fs::write(&kb, crate::keymap::TEMPLATE).unwrap();
        let before = std::fs::read_to_string(&kb).unwrap();
        assert!(before.contains("//"));
        let mut r1 = sample_report();
        let w1 = apply_into(dir1.path(), &mut r1).expect("apply runs");
        assert_eq!(std::fs::read_to_string(&kb).unwrap(), before);
        assert!(!w1.contains(&kb));
        assert!(w1.iter().any(|p| p.ends_with("config.json")));
        assert!(
            r1.refusals
                .iter()
                .any(|c| c.contains("keybindings.json") && c.contains("comments")),
            "{:?}",
            r1.refusals
        );

        // 2. All three files wrong-shaped: none written, each refused.
        let dir2 = tempfile::TempDir::new().unwrap();
        let wrong_cases = [
            ("config.json", "[1, 2, 3]\n"),
            ("keybindings.json", "{ \"not\": \"an array\" }\n"),
            ("snippets.json", "\"a bare string\"\n"),
        ];
        for (name, body) in wrong_cases {
            std::fs::write(dir2.path().join(name), body).unwrap();
        }
        let mut r2 = sample_report();
        let w2 = apply_into(dir2.path(), &mut r2).expect("apply runs");
        assert!(w2.is_empty(), "{w2:?}");
        for (name, body) in wrong_cases {
            assert_eq!(
                std::fs::read_to_string(dir2.path().join(name)).unwrap(),
                body
            );
            assert!(
                r2.refusals.iter().any(|c| c.starts_with(name)),
                "{:?}",
                r2.refusals
            );
        }

        // 3. One wrong-shaped or unparsable file does not block healthy siblings.
        for (label, bad_content, expected_refusal) in [
            ("wrong-shaped config", "[1]\n", "not a JSON object"),
            ("unparsable config", "{ \"a\": }\n", "could not be read"),
        ] {
            let dir = tempfile::TempDir::new().unwrap();
            std::fs::write(dir.path().join("config.json"), bad_content).unwrap();
            let mut r = sample_report();
            let written = apply_into(dir.path(), &mut r).expect("apply runs");
            assert!(
                written.iter().any(|p| p.ends_with("snippets.json")),
                "{label}: snippets must still write: {written:?}"
            );
            assert!(!written.iter().any(|p| p.ends_with("config.json")));
            assert_eq!(
                std::fs::read_to_string(dir.path().join("config.json")).unwrap(),
                bad_content
            );
            assert!(
                r.refusals
                    .iter()
                    .any(|msg| msg.starts_with("config.json") && msg.contains(expected_refusal)),
                "{label}: {:?}",
                r.refusals
            );
        }
    }

    /// Refusals and value conflicts stay in separate lists, and conflict
    /// messages interpolate the setting/snippet name and kept value without
    /// literal `{}` placeholders.
    #[test]
    fn apply_separates_refusals_from_conflicts_and_names_kept_values() {
        let dir = tempfile::TempDir::new().unwrap();
        std::fs::write(dir.path().join("keybindings.json"), crate::keymap::TEMPLATE).unwrap();
        std::fs::write(
            dir.path().join("config.json"),
            r#"{ "format_on_save": false }"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("snippets.json"),
            r#"{ "Main": { "prefix": "m", "body": "mine" } }"#,
        )
        .unwrap();

        let mut report = Report::default();
        report
            .settings
            .insert(String::from("format_on_save"), json!(true));
        report.keybindings.push((
            String::from("ctrl+shift+p"),
            String::from("quick_open"),
            None,
        ));
        report.snippets.insert(
            String::from("Main"),
            json!({ "prefix": "m", "body": "theirs" }),
        );
        apply_into(dir.path(), &mut report).expect("apply runs");

        assert!(
            report
                .refusals
                .iter()
                .any(|r| r.contains("keybindings.json")),
            "{:?}",
            report.refusals
        );
        assert!(
            report
                .conflicts
                .iter()
                .all(|c| !c.contains("left untouched")),
            "{:?}",
            report.conflicts
        );
        let joined = report.conflicts.join("\n");
        assert!(
            joined.contains("format_on_save") && joined.contains("false"),
            "{joined}"
        );
        assert!(joined.contains("Main"), "{joined}");
        assert!(
            !joined.contains('{') && !joined.contains('}'),
            "no literal placeholder braces: {joined}"
        );
    }

    /// #914: importing a VS Code snippet with a regex transform still imports
    /// the snippet but reports a warning instead of breaking silently.
    #[test]
    fn snippet_transforms_warn_during_vscode_import() {
        let doc = json!({
            "Class": {
                "prefix": "cls",
                "body": ["class ${TM_FILENAME_BASE/(.*)/${1:/pascalcase}/}:", "    $0"]
            },
            "Mirror": {
                "prefix": "mir",
                "body": "${1:x} = ${1:x} + 1 # $TM_FILENAME"
            },
            "Colors": { "prefix": "colors", "body": "${1|red,blue|}" }
        });
        let mut report = Report::default();
        convert_snippets(&doc, Some("python"), &mut report);
        assert!(report.snippets.contains_key("Class"));
        assert!(report.snippets.contains_key("Mirror"));
        assert!(report.snippets.contains_key("Colors"));
        assert_eq!(report.warnings.len(), 2, "{:?}", report.warnings);
        assert!(report.warnings[1].contains("Colors"));
        assert!(report.warnings[1].contains("first option"));
        assert!(report.warnings[0].contains("Class"));
        assert!(report.warnings[0].contains("transform"));
    }

    /// #1178: snippets inherit language scope from their filename unless
    /// explicitly scoped, global `.code-snippets` keep no added scope, broken
    /// entries warn, and same-language duplicate names replace with a warning.
    #[test]
    fn snippets_scope_from_filename_global_and_broken_entries() {
        let mut report = Report::default();
        convert_snippets(
            &json!({
                "Print": { "prefix": "log", "body": "print($1)$0" },
                "Scoped": { "prefix": "x", "body": "y", "scope": "rust" },
                "Broken": { "prefix": "no body" }
            }),
            Some("python"),
            &mut report,
        );
        assert_eq!(report.snippets["Print"]["scope"], json!("python"));
        assert_eq!(report.snippets["Scoped"]["scope"], json!("rust"));
        assert!(!report.snippets.contains_key("Broken"));
        assert_eq!(report.warnings.len(), 1);

        let mut global = Report::default();
        convert_snippets(
            &json!({ "Any": { "prefix": "a", "body": "b" } }),
            None,
            &mut global,
        );
        assert!(global.snippets["Any"].get("scope").is_none());

        let mut dup = Report::default();
        convert_snippets(
            &json!({ "main": { "prefix": "a", "body": "first" } }),
            Some("python"),
            &mut dup,
        );
        assert_eq!(dup.snippets.keys().collect::<Vec<_>>(), ["main"]);
        assert!(dup.warnings.is_empty());
        convert_snippets(
            &json!({ "main": { "prefix": "b", "body": "second" } }),
            Some("python"),
            &mut dup,
        );
        assert_eq!(dup.snippets.len(), 1);
        assert_eq!(dup.snippets["main"]["body"], "second");
        assert!(
            dup.warnings
                .iter()
                .any(|w| w.contains("\"main\" is defined twice for python")),
            "{:?}",
            dup.warnings
        );
    }

    /// #1178: same snippet name in multiple languages imports under qualified
    /// keys and writes all to `snippets.json`; a literal `foo (python)` key is
    /// never mistaken for a generated key or overwritten.
    #[test]
    fn snippet_key_disambiguation_across_languages_and_literal_parens() {
        let dir = tempfile::TempDir::new().unwrap();
        let profile = dir.path().join("User");
        std::fs::create_dir_all(profile.join("snippets")).unwrap();
        std::fs::write(profile.join("settings.json"), "{}").unwrap();
        std::fs::write(
            profile.join("snippets/python.json"),
            r#"{ "main": { "prefix": "ifmain", "body": ["if __name__ == \"__main__\":", "\t$0"] } }"#,
        )
        .unwrap();
        std::fs::write(
            profile.join("snippets/rust.json"),
            r#"{ "main": { "prefix": "fnmain", "body": ["fn main() {", "\t$0", "}"] } }"#,
        )
        .unwrap();
        let mut report = scan_profile_with_extensions(&profile, &[]).unwrap();
        assert_eq!(report.snippets.len(), 2, "{:?}", report.snippets);
        assert_eq!(report.snippets["main (python)"]["prefix"], "ifmain");
        assert_eq!(report.snippets["main (python)"]["scope"], "python");
        assert_eq!(report.snippets["main (rust)"]["prefix"], "fnmain");
        assert_eq!(report.snippets["main (rust)"]["scope"], "rust");

        let out = dir.path().join("croft");
        apply_into(&out, &mut report).unwrap();
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(out.join("snippets.json")).unwrap())
                .unwrap();
        let prefixes: Vec<&str> = written
            .as_object()
            .unwrap()
            .values()
            .filter_map(|v| v["prefix"].as_str())
            .collect();
        assert!(prefixes.contains(&"ifmain") && prefixes.contains(&"fnmain"));

        convert_snippets(
            &json!({ "main": { "prefix": "gomain", "body": "func main() {}" } }),
            Some("go"),
            &mut report,
        );
        assert_eq!(report.snippets.len(), 3);
        assert_eq!(report.snippets["main (go)"]["prefix"], "gomain");
        assert!(!report.snippets.contains_key("main"));

        // Literal `foo (python)` stays distinct from generated `foo (python) 2`.
        let mut lit = Report::default();
        convert_snippets(
            &json!({ "foo (python)": { "prefix": "lit", "body": "literal" } }),
            Some("python"),
            &mut lit,
        );
        convert_snippets(
            &json!({ "foo": { "prefix": "foo", "body": "foo" } }),
            Some("python"),
            &mut lit,
        );
        assert_eq!(lit.snippets.len(), 2);
        assert!(lit.warnings.is_empty(), "{:?}", lit.warnings);

        convert_snippets(
            &json!({ "foo": { "prefix": "rs", "body": "rs" } }),
            Some("rust"),
            &mut lit,
        );
        assert_eq!(lit.snippets.len(), 3);
        assert_eq!(lit.snippets["foo (python)"]["prefix"], "lit");
        assert_eq!(lit.snippets["foo (python) 2"]["prefix"], "foo");
        assert_eq!(lit.snippets["foo (rust)"]["prefix"], "rs");

        convert_snippets(
            &json!({ "foo": { "prefix": "foo2", "body": "foo2" } }),
            Some("python"),
            &mut lit,
        );
        assert_eq!(lit.snippets.len(), 3);
        assert_eq!(lit.snippets["foo (python)"]["prefix"], "lit");
        assert_eq!(lit.snippets["foo (python) 2"]["prefix"], "foo2");
    }

    /// #1286: an installed `vscodevim.vim` extension enables `vim_mode`, while
    /// similar-prefix or unrelated extensions leave `vim_mode` unset.
    #[test]
    fn vscodevim_extension_detection_toggles_vim_mode() {
        let dir = tempfile::TempDir::new().unwrap();
        let profile = dir.path().join("User");
        std::fs::create_dir_all(&profile).unwrap();
        let other_ext = dir.path().join("other_ext");
        std::fs::create_dir_all(other_ext.join("vscodevim.vimish-0.1.0")).unwrap();
        std::fs::create_dir_all(other_ext.join("rust-lang.rust-analyzer-0.3.2")).unwrap();
        let without = scan_profile_with_extensions(&profile, &[other_ext]).unwrap();
        assert_eq!(without.settings.get("vim_mode"), None);

        let vim_ext = dir.path().join("vim_ext");
        std::fs::create_dir_all(vim_ext.join("vscodevim.vim-1.30.1")).unwrap();
        let with_vim = scan_profile_with_extensions(&profile, &[vim_ext]).unwrap();
        assert_eq!(with_vim.settings.get("vim_mode"), Some(&json!(true)));
        assert!(!with_vim.is_empty());
    }

    /// An installed extension colour theme converts and installs into croft's
    /// extensions dir, selects itself in a fresh `config.json`, and keeps an
    /// existing `theme` with an explanatory conflict message.
    #[test]
    fn installed_vscode_theme_converts_installs_and_respects_existing_theme() {
        let dir = tempfile::TempDir::new().unwrap();
        let profile = dir.path().join("User");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(
            profile.join("settings.json"),
            r#"{ "workbench.colorTheme": "Fixture Dark", "editor.formatOnSave": true }"#,
        )
        .unwrap();
        let extensions = fixture_extensions(dir.path(), "Fixture Dark");

        let mut report = scan_profile_with_extensions(&profile, std::slice::from_ref(&extensions))
            .expect("the profile scans");
        let theme = report.theme.as_ref().expect("the theme was resolved");
        assert_eq!(theme.label, "Fixture Dark");
        assert_eq!(theme.converted.id, "fixture-dark");
        assert_eq!(report.settings["theme"], json!("fixture-dark"));
        assert!(
            !report
                .unmapped_settings
                .iter()
                .any(|k| k == "workbench.colorTheme")
        );

        let croft = tempfile::TempDir::new().unwrap();
        let croft_ext = croft.path().join("extensions");
        let written = apply_into_dirs(croft.path(), &croft_ext, &mut report).expect("apply runs");
        let manifest = croft_ext.join("theme-fixture-dark").join("extension.toml");
        assert!(manifest.is_file());
        assert!(written.contains(&manifest));
        let config: Value = serde_json::from_str(
            &std::fs::read_to_string(croft.path().join("config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(config["theme"], json!("fixture-dark"));

        // Existing `theme` setting is kept while the converted theme still installs.
        let existing_dir = tempfile::TempDir::new().unwrap();
        std::fs::write(
            existing_dir.path().join("config.json"),
            r#"{ "theme": "nord" }"#,
        )
        .unwrap();
        std::fs::write(
            profile.join("settings.json"),
            r#"{ "workbench.colorTheme": "Fixture Dark" }"#,
        )
        .unwrap();
        let mut conflict_report =
            scan_profile_with_extensions(&profile, &[extensions]).expect("the profile scans");
        let existing_ext = existing_dir.path().join("extensions");
        let written2 = apply_into_dirs(existing_dir.path(), &existing_ext, &mut conflict_report)
            .expect("apply runs");
        assert!(
            existing_ext
                .join("theme-fixture-dark")
                .join("extension.toml")
                .is_file()
        );
        assert!(!written2.contains(&existing_dir.path().join("config.json")));
        let kept: Value = serde_json::from_str(
            &std::fs::read_to_string(existing_dir.path().join("config.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(kept["theme"], json!("nord"));
        assert!(
            conflict_report
                .conflicts
                .iter()
                .any(|c| c.contains("installed and selectable") && c.contains("fixture-dark")),
            "{:?}",
            conflict_report.conflicts
        );
    }

    /// Bundled VS Code theme names/aliases map directly without extensions,
    /// absent built-in themes stay unmapped with a `theme-import` hint, and
    /// broken installed theme JSON degrades to a warning while sibling settings land.
    #[test]
    fn bundled_absent_and_broken_themes_resolve_or_warn_cleanly() {
        let dir = tempfile::TempDir::new().unwrap();
        let profile = dir.path().join("User");
        std::fs::create_dir_all(&profile).unwrap();

        for (label, expected_id) in [
            ("Monokai", "monokai"),
            ("Solarized Dark", "solarized-dark"),
            ("solarized dark", "solarized-dark"),
            ("One Dark Pro", "one-dark-pro"),
            ("Dracula", "dracula"),
            ("Nord", "nord"),
            ("GitHub Dark", "github-dark"),
            ("Default Light Modern", "light"),
            ("Light Modern", "light"),
            ("Default High Contrast", "hc-black"),
            ("Default High Contrast Light", "hc-light"),
        ] {
            std::fs::write(
                profile.join("settings.json"),
                format!(r#"{{ "workbench.colorTheme": "{label}" }}"#),
            )
            .unwrap();
            let mut report = scan_profile_with_extensions(&profile, &[]).expect("profile scans");
            assert_eq!(
                report.settings.get("theme"),
                Some(&json!(expected_id)),
                "bundled label {label:?}"
            );
            assert!(report.theme.is_none());
            assert!(
                !report
                    .unmapped_settings
                    .iter()
                    .any(|k| k == "workbench.colorTheme")
            );
            assert!(
                report.warnings.is_empty(),
                "{label:?}: {:?}",
                report.warnings
            );
            let croft = tempfile::TempDir::new().unwrap();
            apply_into_dirs(croft.path(), &croft.path().join("extensions"), &mut report)
                .expect("apply runs");
            let config: Value = serde_json::from_str(
                &std::fs::read_to_string(croft.path().join("config.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(config["theme"], json!(expected_id));
        }

        // Absent built-in theme stays unmapped with manual import hint.
        std::fs::write(
            profile.join("settings.json"),
            r#"{ "workbench.colorTheme": "Dark+" }"#,
        )
        .unwrap();
        let ext_other = fixture_extensions(dir.path(), "Something Else");
        let absent = scan_profile_with_extensions(&profile, &[ext_other]).expect("profile scans");
        assert!(absent.theme.is_none());
        assert!(!absent.settings.contains_key("theme"));
        assert_eq!(
            absent.unmapped_settings,
            vec![String::from("workbench.colorTheme")]
        );
        assert!(
            absent
                .warnings
                .iter()
                .any(|w| w.contains("Dark+") && w.contains("theme-import")),
            "{:?}",
            absent.warnings
        );

        // Broken theme JSON degrades to a warning without dropping sibling settings.
        let broken_root = tempfile::TempDir::new().unwrap();
        std::fs::write(
            profile.join("settings.json"),
            r#"{ "workbench.colorTheme": "Broken", "editor.formatOnSave": true }"#,
        )
        .unwrap();
        let ext_broken = fixture_extensions(broken_root.path(), "Broken");
        std::fs::write(
            ext_broken
                .join("acme.fixture-theme-1.2.0")
                .join("themes")
                .join("fixture.json"),
            "{ not json",
        )
        .unwrap();
        let broken = scan_profile_with_extensions(&profile, &[ext_broken]).expect("profile scans");
        assert!(broken.theme.is_none());
        assert_eq!(broken.settings["format_on_save"], json!(true));
        assert!(
            broken
                .warnings
                .iter()
                .any(|w| w.contains("could not be converted")),
            "{:?}",
            broken.warnings
        );
    }

    /// VS Code leaves old versions of an extension in place; the newest
    /// wins, by version, not by byte order (where `1.10.0` sorts before
    /// `1.9.0`). A theme path that climbs out of its extension is skipped.
    #[test]
    fn the_newest_installed_version_wins_and_an_escaping_path_is_skipped() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().join("extensions");
        for (version, file) in [
            ("1.9.0", "old.json"),
            ("1.10.0", "new.json"),
            ("1.2.0", "older.json"),
        ] {
            let ext = root.join(format!("acme.fixture-theme-{version}"));
            std::fs::create_dir_all(ext.join("themes")).unwrap();
            std::fs::write(
                ext.join("package.json"),
                format!(
                    r#"{{ "contributes": {{ "themes": [ {{ "label": "Fixture Dark", "uiTheme": "vs-dark", "path": "./themes/{file}" }} ] }} }}"#
                ),
            )
            .unwrap();
            std::fs::write(
                ext.join("themes").join(file),
                r#"{ "name": "Fixture Dark", "type": "dark", "colors": {} }"#,
            )
            .unwrap();
        }
        let found = find_installed_themes("Fixture Dark", std::slice::from_ref(&root));
        let names: Vec<String> = found
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["new.json", "old.json", "older.json"]);

        let escaping = root.join("evil.theme-1.0.0");
        std::fs::create_dir_all(&escaping).unwrap();
        std::fs::write(
            escaping.join("package.json"),
            r#"{ "contributes": { "themes": [ { "label": "Evil", "path": "../../../etc/passwd" }, { "label": "Evil", "path": "/etc/passwd" } ] } }"#,
        )
        .unwrap();
        assert!(find_installed_themes("Evil", &[root]).is_empty());
    }

    /// #916: `theme_extension_dirs_under` follows the product folder (falling
    /// back to all 5 products for custom `--from` paths), and `user_dir_in`
    /// descends into `User` only when the parent holds no profile files itself.
    #[test]
    fn profile_discovery_product_user_dir_and_extension_dirs() {
        let home = Path::new("/home/t");
        for (user_dir, expected) in [
            ("/home/t/.config/Code/User", ".vscode/extensions"),
            (
                "/home/t/.config/Code - Insiders/User",
                ".vscode-insiders/extensions",
            ),
            ("/home/t/.config/VSCodium/User", ".vscode-oss/extensions"),
            ("/home/t/.config/Cursor/User", ".cursor/extensions"),
            ("/home/t/.config/Windsurf/User", ".windsurf/extensions"),
        ] {
            assert_eq!(
                theme_extension_dirs_under(home, Path::new(user_dir)),
                vec![home.join(expected)],
                "{user_dir}"
            );
        }
        let all = theme_extension_dirs_under(home, Path::new("/tmp/somewhere"));
        assert_eq!(all[0], home.join(".vscode/extensions"));
        assert_eq!(all.len(), 5);

        let code = tempfile::TempDir::new().unwrap();
        let user = code.path().join("User");
        std::fs::create_dir(&user).unwrap();
        assert_eq!(user_dir_in(code.path()), code.path(), "empty User");

        std::fs::write(user.join("keybindings.json"), "[]").unwrap();
        assert_eq!(user_dir_in(code.path()), user);
        assert_eq!(user_dir_in(&user), user);

        std::fs::write(code.path().join("settings.json"), "{}").unwrap();
        assert_eq!(user_dir_in(code.path()), code.path());
    }

    /// Scanning an empty directory yields an empty report; scanning a full
    /// profile converts JSONC settings, keybindings, and per-language snippets.
    #[test]
    fn scan_profile_end_to_end_and_empty_directory() {
        let dir = tempfile::TempDir::new().unwrap();
        assert!(
            scan_profile(dir.path())
                .expect("empty profile scans")
                .is_empty()
        );

        std::fs::write(
            dir.path().join("settings.json"),
            r#"{
                // VS Code writes JSONC here
                "editor.formatOnSave": true,
                "editor.fontSize": 13,
            }"#,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("keybindings.json"),
            r#"[{ "key": "ctrl+s", "command": "workbench.action.files.save" }]"#,
        )
        .unwrap();
        std::fs::create_dir(dir.path().join("snippets")).unwrap();
        std::fs::write(
            dir.path().join("snippets").join("rust.json"),
            r##"{ "Test": { "prefix": "tst", "body": "#[test]" } }"##,
        )
        .unwrap();

        let report = scan_profile(dir.path()).expect("the profile scans");
        assert_eq!(report.settings["format_on_save"], json!(true));
        assert_eq!(
            report.unmapped_settings,
            vec![String::from("editor.fontSize")]
        );
        assert_eq!(
            report.keybindings,
            vec![(String::from("ctrl+s"), String::from("save_file"), None)]
        );
        assert_eq!(report.snippets["Test"]["scope"], json!("rust"));
    }
}
