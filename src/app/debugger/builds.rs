//! Debug builds: a launch.json `cargo` config's build, F5's C/C++ build and a single Rust
//! file's, each on a worker thread, and launching lldb-dap on the binary they make.

use super::*;

impl App {
    /// Run a launch's `cargo` build on a background thread (#1392); the
    /// drain launches the config once cargo names the executable.
    pub(in crate::app) fn start_cargo_program_build(
        &mut self,
        rc: crate::dap::configs::ResolvedConfig,
        slot: LaunchSlot,
        spec: crate::dap::configs::CargoSpec,
    ) {
        let cwd = rc
            .cwd
            .clone()
            .unwrap_or_else(|| self.active_workspace_root());
        let line = format!("cargo {}", spec.args.join(" "));
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::dap::configs::build_cargo_program(&spec, &cwd));
        });
        self.run_debug.feedback = Some(format!("Building with {line}\u{2026}"));
        self.run_debug.feedback_is_error = false;
        self.status = format!(
            "config \"{}\": building with {line} \u{2014} debug starts when it succeeds",
            rc.name
        );
        let root = self.tree.root.clone();
        self.pending_cargo_launches
            .push((rx, Box::new(rc), slot, root));
    }

    /// Launch every `cargo` config whose build finished, or report why it
    /// did not. True when anything landed.
    pub(in crate::app) fn drain_pending_cargo_launch(&mut self) -> bool {
        use std::sync::mpsc::TryRecvError;
        let mut landed = false;
        let mut i = 0;
        while i < self.pending_cargo_launches.len() {
            let result = match self.pending_cargo_launches[i].0.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => {
                    i += 1;
                    continue;
                }
                Err(TryRecvError::Disconnected) => Err(String::from("the build thread died")),
            };
            let (_, mut rc, slot, build_root) = self.pending_cargo_launches.remove(i);
            landed = true;
            // Re-rooting mid-build would otherwise launch the old
            // workspace's binary in the new one.
            if build_root != self.tree.root {
                self.status = format!(
                    "config \"{}\": cargo finished, but the workspace changed — launch it again from its workspace",
                    rc.name
                );
                continue;
            }
            match result {
                Ok(program) => {
                    rc.program = Some(program.to_string_lossy().into_owned());
                    self.launch_resolved_in(*rc, slot);
                }
                Err(e) => self.debug_error(format!("config \"{}\": {e}", rc.name)),
            }
        }
        landed
    }
}

impl App {
    /// Start building the program F5 on the C/C++ file `path` debugs
    /// (#1359): the project's CMake target, else the file with its
    /// `compile_commands.json` flags, else the file alone. The build runs
    /// on its own thread so a long one leaves the UI live; F5 again
    /// replaces it.
    pub(in crate::app) fn begin_debug_build(&mut self, path: &Path) {
        let (tx, rx) = std::sync::mpsc::channel();
        // The root that owns the file: an added folder's project, not the
        // primary's.
        let workspace = self
            .roots
            .owning_root(path)
            .unwrap_or_else(|| self.roots.primary())
            .to_path_buf();
        let source = path.to_path_buf();
        let cache = croft_cache_dir().join("debug-builds");
        std::thread::spawn(move || {
            let _ = tx.send(crate::cpp_build::build_for_debug(
                &workspace, &source, &cache,
            ));
        });
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let msg = format!("Building {name} for debugging…");
        self.run_debug.feedback = Some(msg.clone());
        self.run_debug.feedback_is_error = false;
        self.status = msg;
        self.debug.build = Some((path.to_path_buf(), rx));
    }

    /// F5's C/C++ build, once it is done: the source it debugs and the
    /// build's result. `None` while it runs or when none was started.
    pub(in crate::app) fn take_debug_build(
        &mut self,
    ) -> Option<(
        PathBuf,
        Result<crate::cpp_build::Built, crate::cpp_build::Failed>,
    )> {
        let (_, rx) = self.debug.build.as_ref()?;
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(crate::cpp_build::Failed {
                summary: String::from("the build stopped without a result"),
                output: String::new(),
            }),
        };
        let (source, _) = self.debug.build.take()?;
        Some((source, result))
    }

    /// Launch lldb-dap once F5's C/C++ build is done, or report why it
    /// failed with the build's whole output in OUTPUT's "Debug Build"
    /// channel. True when the build finished this tick.
    pub(in crate::app) fn poll_debug_build(&mut self) -> bool {
        let Some((source, result)) = self.take_debug_build() else {
            return false;
        };
        match result {
            Ok(built) => {
                self.launch_lldb(&built.binary, &source);
                if !self.run_debug.feedback_is_error {
                    let line = self.run_debug.feedback.take().unwrap_or_default();
                    self.run_debug.feedback = Some(format!("{line}, built by {}", built.how));
                }
            }
            Err(failed) => {
                const CHANNEL: &str = "Debug Build";
                crate::output::clear(CHANNEL);
                for line in failed.output.lines() {
                    crate::output::push(CHANNEL, crate::output::OutputLevel::Error, line);
                }
                self.debug_error(format!(
                    "Build for debug failed: {} (full output in OUTPUT › {CHANNEL})",
                    failed.summary
                ));
            }
        }
        true
    }

    /// Launch lldb-dap on an already-built `binary`, attributing status to
    /// `label_path` (the source for a compiled language, or the binary itself
    /// for a directly-debugged executable). Shared by the compiled-source path
    /// and the executable-binary path so neither duplicates the launch plumbing.
    pub(in crate::app) fn launch_lldb(&mut self, binary: &Path, label_path: &Path) {
        let Some(adapter) = lldb_dap_path() else {
            self.debug_error(lldb_dap_missing_message());
            return;
        };
        let breakpoints = self.collect_editor_breakpoints();
        let cwd = label_path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("rs"))
            .then(|| find_cargo_package_dir(label_path))
            .flatten()
            .unwrap_or_else(|| {
                label_path
                    .parent()
                    .unwrap_or(self.workspace_root())
                    .to_path_buf()
            });
        match crate::dap::session::DapSession::launch_with(
            &adapter,
            &[],
            &cwd,
            crate::dap::session::lldb_launch_request(binary, false),
            breakpoints,
        ) {
            Ok(session) => {
                let name = label_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                self.adopt_debug_session(name.clone(), session, LaunchSlot::Replace);
                self.run_debug.feedback = Some(format!("Debugging {name} (lldb)"));
                self.run_debug.feedback_is_error = false;
                self.status =
                    format!("Debugging {name} via lldb-dap — F5 continue · Shift+F5 stop");
                self.reveal_debug_view();
            }
            Err(e) => {
                self.debug_error(format!("Failed to start lldb-dap: {e}"));
            }
        }
    }

    /// Build a debuggable binary for the Rust source file `path` (#997).
    /// When `path` lives inside a Cargo package, builds via `cargo build`
    /// (preserving edition, dependencies, `build.rs`, and target selection);
    /// for a loose `.rs` file outside any crate, compiles with
    /// `rustc --edition 2021 -g` into the debug-builds cache directory so no
    /// `*.dbg` artifact pollutes the source tree. C and C++ build through
    /// their project instead (`begin_debug_build`, #1359).
    pub(in crate::app) fn build_debuggable_binary(&self, path: &Path) -> std::io::Result<PathBuf> {
        let cache = croft_cache_dir().join("debug-builds");
        build_rust_debug_binary(path, &cache, &[])
    }
}

/// Walk up from `source` to find the nearest Cargo package directory (a
/// `Cargo.toml` carrying a `[package]` section, skipping virtual workspace
/// roots) (#997).
pub(in crate::app) fn find_cargo_package_dir(source: &Path) -> Option<PathBuf> {
    let mut dir = source.parent()?;
    loop {
        let manifest = dir.join("Cargo.toml");
        if manifest.is_file()
            && let Ok(raw) = std::fs::read_to_string(&manifest)
            && let Ok(val) = toml::from_str::<toml::Value>(&raw)
            && val.get("package").is_some()
        {
            return Some(dir.to_path_buf());
        }
        dir = dir.parent()?;
    }
}

/// Infer the `CargoSpec` to build when debugging Rust source `source` inside
/// Cargo package `pkg_dir` (#997): matches explicit `[[bin]]` / `[[example]]`
/// entries, conventional `src/bin/*` and `examples/*`, `package.default-run`,
/// or the crate's primary `src/main.rs`.
pub(in crate::app) fn cargo_spec_for_rust_source(
    pkg_dir: &Path,
    source: &Path,
) -> crate::dap::configs::CargoSpec {
    let manifest_raw = std::fs::read_to_string(pkg_dir.join("Cargo.toml")).unwrap_or_default();
    let manifest: Option<toml::Value> = toml::from_str(&manifest_raw).ok();
    let canonical = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let src_canon = canonical(source);
    let matches_source = |candidate: PathBuf| canonical(&candidate) == src_canon;

    let mut chosen: Option<(&str, String)> = None;
    if let Some(ref val) = manifest {
        if let Some(bins) = val.get("bin").and_then(toml::Value::as_array) {
            for bin in bins {
                let Some(name) = bin.get("name").and_then(toml::Value::as_str) else {
                    continue;
                };
                let matched = match bin.get("path").and_then(toml::Value::as_str) {
                    Some(rel) => matches_source(pkg_dir.join(rel)),
                    None => {
                        matches_source(pkg_dir.join("src/bin").join(format!("{name}.rs")))
                            || matches_source(pkg_dir.join("src/bin").join(name).join("main.rs"))
                    }
                };
                if matched {
                    chosen = Some(("bin", name.to_string()));
                    break;
                }
            }
        }
        if chosen.is_none()
            && let Some(examples) = val.get("example").and_then(toml::Value::as_array)
        {
            for ex in examples {
                let Some(name) = ex.get("name").and_then(toml::Value::as_str) else {
                    continue;
                };
                let matched = match ex.get("path").and_then(toml::Value::as_str) {
                    Some(rel) => matches_source(pkg_dir.join(rel)),
                    None => {
                        matches_source(pkg_dir.join("examples").join(format!("{name}.rs")))
                            || matches_source(pkg_dir.join("examples").join(name).join("main.rs"))
                    }
                };
                if matched {
                    chosen = Some(("example", name.to_string()));
                    break;
                }
            }
        }
    }

    if chosen.is_none()
        && let Ok(rel) = src_canon.strip_prefix(canonical(pkg_dir))
    {
        let comps: Vec<String> = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        match comps.as_slice() {
            [a, b, file] if a == "src" && b == "bin" && file.ends_with(".rs") => {
                if let Some(stem) = file.strip_suffix(".rs") {
                    chosen = Some(("bin", stem.to_string()));
                }
            }
            [a, b, name, file] if a == "src" && b == "bin" && file == "main.rs" => {
                chosen = Some(("bin", name.clone()));
            }
            [a, file] if a == "examples" && file.ends_with(".rs") => {
                if let Some(stem) = file.strip_suffix(".rs") {
                    chosen = Some(("example", stem.to_string()));
                }
            }
            [a, name, file] if a == "examples" && file == "main.rs" => {
                chosen = Some(("example", name.clone()));
            }
            _ => {}
        }
    }

    if chosen.is_none()
        && let Some(ref val) = manifest
        && let Some(pkg) = val.get("package")
    {
        if let Some(default_run) = pkg.get("default-run").and_then(toml::Value::as_str) {
            chosen = Some(("bin", default_run.to_string()));
        } else if let Some(pkg_name) = pkg.get("name").and_then(toml::Value::as_str)
            && pkg_dir.join("src/main.rs").is_file()
        {
            chosen = Some(("bin", pkg_name.to_string()));
        }
    }

    let mut args = vec![String::from("build")];
    let (kind, name) = match chosen {
        Some(("example", target)) => {
            args.push(String::from("--example"));
            args.push(target.clone());
            (Some(String::from("example")), Some(target))
        }
        Some((_, target)) => {
            args.push(String::from("--bin"));
            args.push(target.clone());
            (Some(String::from("bin")), Some(target))
        }
        None => (Some(String::from("bin")), None),
    };
    crate::dap::configs::CargoSpec {
        args,
        name,
        kind,
        env: std::collections::BTreeMap::new(),
        cwd: Some(pkg_dir.to_path_buf()),
    }
}

/// Build `path` via Cargo when it belongs to a package, or with `rustc
/// --edition 2021 -g` into `cache_dir` when it is a standalone `.rs` file
/// (#997). `extra_env` lets tests isolate `CARGO_TARGET_DIR`.
pub(in crate::app) fn build_rust_debug_binary(
    path: &Path,
    cache_dir: &Path,
    extra_env: &[(&str, &Path)],
) -> std::io::Result<PathBuf> {
    if let Some(pkg_dir) = find_cargo_package_dir(path) {
        let mut spec = cargo_spec_for_rust_source(&pkg_dir, path);
        for (k, v) in extra_env {
            spec.env
                .insert((*k).to_string(), v.to_string_lossy().into_owned());
        }
        return crate::dap::configs::build_cargo_program(&spec, &pkg_dir)
            .map_err(std::io::Error::other);
    }
    std::fs::create_dir_all(cache_dir)?;
    let canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::hash::Hash::hash(&canon, &mut hasher);
    let hash = std::hash::Hasher::finish(&hasher);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("main");
    let out = cache_dir.join(format!("{stem}-{hash:016x}.dbg"));
    // .output(), never .status(): the compiler must not inherit croft's
    // TTY - a compile error would spray its diagnostics over the UI
    // (same class as the pdftoppm trailer-dictionary spray).
    let cmd_out = std::process::Command::new("rustc")
        .arg("--edition")
        .arg("2021")
        .arg("-g")
        .arg("-o")
        .arg(&out)
        .arg(path)
        .output()?;
    if !cmd_out.status.success() {
        let stderr = String::from_utf8_lossy(&cmd_out.stderr);
        return Err(std::io::Error::other(format!(
            "rustc exited with {}: {}",
            cmd_out.status,
            stderr.trim()
        )));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #997: debugging a Rust file inside a Cargo crate builds via `cargo build`
    /// (honoring edition 2021+, `[[bin]]` / `src/bin/*`, and leaving no `src/main.dbg`),
    /// while a loose `.rs` file compiles with `--edition 2021` into the cache dir.
    #[test]
    fn rust_debug_build_uses_cargo_for_crates_and_cache_edition_2021_for_loose_files() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("cache");

        let crate_dir = tmp.path().join("rdbg");
        std::fs::create_dir_all(crate_dir.join("src/bin")).unwrap();
        std::fs::write(
            crate_dir.join("Cargo.toml"),
            "[package]\nname = \"rdbg\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        let main_rs = crate_dir.join("src/main.rs");
        let tool_rs = crate_dir.join("src/bin/tool.rs");
        std::fs::write(
            &main_rs,
            "fn main() { let id = u32::try_from(42i64).unwrap(); println!(\"{id}\"); }\n",
        )
        .unwrap();
        std::fs::write(
            &tool_rs,
            "fn main() { let id = u32::try_from(7i64).unwrap(); println!(\"{id}\"); }\n",
        )
        .unwrap();

        assert_eq!(
            find_cargo_package_dir(&main_rs).as_deref(),
            Some(crate_dir.as_path())
        );
        let main_spec = cargo_spec_for_rust_source(&crate_dir, &main_rs);
        assert_eq!(main_spec.args, vec!["build", "--bin", "rdbg"]);
        let tool_spec = cargo_spec_for_rust_source(&crate_dir, &tool_rs);
        assert_eq!(tool_spec.args, vec!["build", "--bin", "tool"]);

        let target_dir = tmp.path().join("cargo-target");
        let bin = build_rust_debug_binary(&main_rs, &cache, &[("CARGO_TARGET_DIR", &target_dir)])
            .expect("cargo build must succeed for edition 2021 crate");
        assert!(bin.is_file(), "built binary must exist: {}", bin.display());
        assert_eq!(bin.file_name().and_then(|n| n.to_str()), Some("rdbg"));
        assert!(
            !crate_dir.join("src/main.dbg").exists(),
            "no src/main.dbg artifact may be written into the crate source tree"
        );

        let tool_bin =
            build_rust_debug_binary(&tool_rs, &cache, &[("CARGO_TARGET_DIR", &target_dir)])
                .expect("cargo build --bin tool must succeed");
        assert_eq!(tool_bin.file_name().and_then(|n| n.to_str()), Some("tool"));

        // Loose `.rs` file outside any Cargo crate compiles with edition 2021 into cache dir.
        let loose_dir = tmp.path().join("loose");
        std::fs::create_dir_all(&loose_dir).unwrap();
        let loose_rs = loose_dir.join("solo.rs");
        std::fs::write(
            &loose_rs,
            "fn main() { let id = u32::try_from(99i64).unwrap(); println!(\"{id}\"); }\n",
        )
        .unwrap();
        assert_eq!(find_cargo_package_dir(&loose_rs), None);
        let loose_bin = build_rust_debug_binary(&loose_rs, &cache, &[])
            .expect("loose edition 2021 file must compile with rustc");
        assert!(loose_bin.is_file());
        assert!(
            loose_bin.starts_with(&cache),
            "loose .rs debug binary must land in cache dir, got {}",
            loose_bin.display()
        );
        assert!(
            !loose_dir.join("solo.dbg").exists(),
            "loose .rs debug binary must not pollute the source directory"
        );
    }
}
