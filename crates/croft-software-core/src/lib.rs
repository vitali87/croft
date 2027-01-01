//! Core foundational primitives, process orchestration, git backend,
//! persistent session host, and CRDT collaboration layer for `croft-software`.

#[cfg(test)]
#[global_allocator]
static COUNTING: alloc_count::Counting = alloc_count::Counting;

#[cfg(all(not(test), feature = "test-hooks"))]
static REAL_BINARY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Mark this process as the real `croft` executable rather than a unit-test
/// harness. Cargo unifies `[dev-dependencies]`'s `test-hooks` feature into the
/// `croft` binary during `cargo test --test cli` / `cargo test --workspace`;
/// calling this at the start of `main()` keeps every [`in_test_harness`] guard
/// inactive for the real executable. Compiles to a no-op outside `test-hooks`.
#[inline(always)]
pub fn mark_real_binary() {
    #[cfg(all(not(test), feature = "test-hooks"))]
    REAL_BINARY.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// True while running inside a unit-test harness (`#[cfg(test)]` in this crate,
/// or an upstream workspace crate's unit-test binary with `test-hooks` enabled),
/// and `false` in production builds (compile-time constant) and in the real
/// `croft` executable after [`mark_real_binary`].
#[inline(always)]
pub fn in_test_harness() -> bool {
    #[cfg(test)]
    {
        true
    }
    #[cfg(all(not(test), feature = "test-hooks"))]
    {
        !REAL_BINARY.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(any(test, feature = "test-hooks")))]
    {
        false
    }
}

#[cfg(any(test, feature = "test-hooks"))]
pub mod alloc_count;
pub mod asciicast;
pub mod cell_map;
pub mod collab;
pub mod color_depth;
pub mod command_history;
pub mod command_registry;
pub mod deep_link;
pub mod default_formatter;
pub mod diff;
pub mod editorconfig;
pub mod exception_prefs;
pub mod ext_proto;
pub mod file_encoding;
pub mod file_index;
pub mod git;
pub mod glob_list;
pub mod gradient;
pub mod hot_exit;
pub mod idle_wait;
pub mod io_cap;
pub mod jobs;
pub mod jsonc;
pub mod jsonc_edit;
pub mod keymap;
pub mod layout_prefs;
pub mod line_edit;
pub mod magic;
pub mod notebook_json;
pub mod oom;
pub mod output;
pub mod packed_lines;
pub mod paths;
pub mod permalink;
pub mod pointer_shape;
pub mod private_file;
pub mod proc;
pub mod profiles;
pub mod program_status;
pub mod python_env;
pub mod recent;
pub mod session;
pub mod session_host;
pub mod session_record;
pub mod session_state;
pub mod shell_integration;
pub mod snippets;
pub mod ssh_hosts;
pub mod startup_gate;
pub mod sticky_notes;
#[cfg(any(test, feature = "test-hooks"))]
pub mod test_budget;
#[cfg(any(test, feature = "test-hooks"))]
pub mod test_git;
pub mod tex_text;
pub mod text_edit;
pub mod workspace;
