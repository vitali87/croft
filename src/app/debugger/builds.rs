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
        self.start_program_build(rc, slot, line, move || {
            crate::dap::configs::build_cargo_program(&spec, &cwd)
        });
    }

    /// Build off the UI thread. A stop or workspace switch discards the
    /// result before a session can start, even with a long SDK restore.
    pub(in crate::app) fn start_program_build(
        &mut self,
        rc: crate::dap::configs::ResolvedConfig,
        slot: LaunchSlot,
        line: String,
        build: impl FnOnce() -> Result<PathBuf, String> + Send + 'static,
    ) {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(build());
        });
        self.run_debug.feedback = Some(format!("Building with {line}\u{2026}"));
        self.run_debug.feedback_is_error = false;
        self.status = format!(
            "config \"{}\": building with {line} \u{2014} debug starts when it succeeds",
            rc.name
        );
        let root = self.tree.root.clone();
        self.pending_program_launches
            .push((rx, Box::new(rc), slot, root));
    }

    /// Launch every config whose build finished, or report why it
    /// did not. True when anything landed.
    pub(in crate::app) fn drain_pending_program_launch(&mut self) -> bool {
        use std::sync::mpsc::TryRecvError;
        let mut landed = false;
        let mut i = 0;
        while i < self.pending_program_launches.len() {
            let result = match self.pending_program_launches[i].0.try_recv() {
                Ok(r) => r,
                Err(TryRecvError::Empty) => {
                    i += 1;
                    continue;
                }
                Err(TryRecvError::Disconnected) => Err(String::from("the build thread died")),
            };
            let (_, mut rc, slot, build_root) = self.pending_program_launches.remove(i);
            landed = true;
            // Re-rooting mid-build would otherwise launch the old
            // workspace's binary in the new one.
            if build_root != self.tree.root {
                self.status = format!(
                    "config \"{}\": {} finished, but the workspace changed — launch it again from its workspace",
                    rc.name,
                    if rc.kind == crate::dap::session::AdapterKind::Netcoredbg {
                        "dotnet"
                    } else {
                        "cargo"
                    }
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
    /// Start building the program F5 on the C/C++ or Rust file `path`
    /// debugs. C/C++ (#1359): the project's CMake target, else the file
    /// with its `compile_commands.json` flags, else the file alone. Rust
    /// (#997): `cargo build` of the target the file belongs to, else the
    /// loose file with `rustc`. The build runs on its own thread so a long
    /// one (a cold `cargo build`, a held Cargo lock) leaves the UI live; F5
    /// again replaces it.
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
        let rust = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("rs"));
        std::thread::spawn(move || {
            let _ = tx.send(if rust {
                build_rust_debug_binary(&source, &cache, &[])
            } else {
                crate::cpp_build::build_for_debug(&workspace, &source, &cache)
            });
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

    /// F5's C/C++ or Rust build, once it is done: the source it debugs and the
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

    /// Launch lldb-dap once F5's C/C++ or Rust build is done, or report why it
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
        let mut request = crate::dap::session::lldb_launch_request(binary, false);
        if crate::dap::session::is_rust_lldb_target(Some(label_path), Some(&cwd))
            || crate::dap::session::is_rust_lldb_target(Some(binary), Some(&cwd))
        {
            let Some(formatters) = self.rust_formatters_or_park(&cwd, || ParkedLaunch::Built {
                binary: binary.to_path_buf(),
                label: label_path.to_path_buf(),
            }) else {
                return;
            };
            request = crate::dap::session::with_lldb_init_commands(request, &formatters);
        }
        match crate::dap::session::DapSession::launch_with(
            &adapter,
            &[],
            &cwd,
            request,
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
        let pkg_name = pkg.get("name").and_then(toml::Value::as_str);
        let main_rs = pkg_dir.join("src/main.rs");
        // `src/main.rs` is the package's own binary, named after the
        // package: it names the target before `default-run` can, which
        // only picks one for a file no target claims (a module).
        if let Some(pkg_name) = pkg_name
            && matches_source(main_rs.clone())
        {
            chosen = Some(("bin", pkg_name.to_string()));
        } else if let Some(default_run) = pkg.get("default-run").and_then(toml::Value::as_str) {
            chosen = Some(("bin", default_run.to_string()));
        } else if let Some(pkg_name) = pkg_name
            && main_rs.is_file()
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
    // A program built to debug carries full debug info whatever the
    // project's dev profile says (`debug = false`, `strip = true`), as
    // `rustc -g` did. Both values are the dev profile's defaults, so a
    // project that keeps them builds exactly what `cargo build` does.
    let env = [
        ("CARGO_PROFILE_DEV_DEBUG", "true"),
        ("CARGO_PROFILE_DEV_STRIP", "false"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    crate::dap::configs::CargoSpec {
        args,
        name,
        kind,
        env,
        cwd: Some(pkg_dir.to_path_buf()),
    }
}

/// Build `path` via Cargo when it belongs to a package, or with `rustc
/// --edition 2021 -g` into `cache_dir` when it is a standalone `.rs` file
/// (#997). `extra_env` lets tests isolate `CARGO_TARGET_DIR`. Blocking:
/// F5 runs it on `begin_debug_build`'s thread.
pub(in crate::app) fn build_rust_debug_binary(
    path: &Path,
    cache_dir: &Path,
    extra_env: &[(&str, &Path)],
) -> Result<crate::cpp_build::Built, crate::cpp_build::Failed> {
    use crate::cpp_build::{Built, Failed};
    let failed = |summary: String, output: String| Failed { summary, output };
    if let Some(pkg_dir) = find_cargo_package_dir(path) {
        let mut spec = cargo_spec_for_rust_source(&pkg_dir, path);
        for (k, v) in extra_env {
            spec.env
                .insert((*k).to_string(), v.to_string_lossy().into_owned());
        }
        return match crate::dap::configs::build_cargo_program(&spec, &pkg_dir) {
            Ok(binary) => Ok(Built {
                binary,
                how: format!("cargo {}", spec.args.join(" ")),
            }),
            Err(e) => Err(failed(e.clone(), e)),
        };
    }
    std::fs::create_dir_all(cache_dir)
        .map_err(|e| failed(format!("{}: {e}", cache_dir.display()), String::new()))?;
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
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| failed(format!("rustc: {e}"), String::new()))?;
    if !cmd_out.status.success() {
        let stderr = String::from_utf8_lossy(&cmd_out.stderr).into_owned();
        let first_error = stderr
            .lines()
            .find(|l| l.contains("error"))
            .or_else(|| stderr.lines().find(|l| !l.trim().is_empty()))
            .unwrap_or("")
            .trim()
            .to_string();
        return Err(failed(
            format!("rustc failed ({}): {first_error}", cmd_out.status),
            stderr,
        ));
    }
    Ok(Built {
        binary: out,
        how: String::from("rustc -g"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #997: debugging a Rust file inside a Cargo crate builds via `cargo build`
    /// (honoring edition 2021+, `[[bin]]` / `src/bin/*`, `src/main.rs` before
    /// `default-run`, full debug info whatever the dev profile says, and leaving
    /// no `src/main.dbg`), while a loose `.rs` file compiles with
    /// `--edition 2021` into the cache dir.
    #[test]
    fn rust_debug_build_uses_cargo_for_crates_and_cache_edition_2021_for_loose_files() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("cache");

        let crate_dir = tmp.path().join("rdbg");
        std::fs::create_dir_all(crate_dir.join("src/bin")).unwrap();
        // `default-run` names another binary, and the dev profile carries
        // no debug info: neither may change what F5 debugs or how.
        std::fs::write(
            crate_dir.join("Cargo.toml"),
            "[package]\nname = \"rdbg\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\
             default-run = \"tool\"\n\n[profile.dev]\ndebug = false\nstrip = true\n",
        )
        .unwrap();
        let main_rs = crate_dir.join("src/main.rs");
        let tool_rs = crate_dir.join("src/bin/tool.rs");
        let helper_rs = crate_dir.join("src/helper.rs");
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
        assert_eq!(
            main_spec.args,
            vec!["build", "--bin", "rdbg"],
            "src/main.rs is the package's own binary, whatever default-run says"
        );
        assert_eq!(
            main_spec
                .env
                .get("CARGO_PROFILE_DEV_DEBUG")
                .map(String::as_str),
            Some("true")
        );
        let tool_spec = cargo_spec_for_rust_source(&crate_dir, &tool_rs);
        assert_eq!(tool_spec.args, vec!["build", "--bin", "tool"]);
        // A module no target claims debugs the package's default-run.
        let helper_spec = cargo_spec_for_rust_source(&crate_dir, &helper_rs);
        assert_eq!(helper_spec.args, vec!["build", "--bin", "tool"]);

        let target_dir = tmp.path().join("cargo-target");
        let built = build_rust_debug_binary(&main_rs, &cache, &[("CARGO_TARGET_DIR", &target_dir)])
            .expect("cargo build must succeed for edition 2021 crate");
        let bin = built.binary;
        assert!(bin.is_file(), "built binary must exist: {}", bin.display());
        assert_eq!(bin.file_name().and_then(|n| n.to_str()), Some("rdbg"));
        assert_eq!(built.how, "cargo build --bin rdbg");
        #[cfg(all(
            target_os = "linux",
            target_endian = "little",
            target_pointer_width = "64"
        ))]
        assert!(
            elf_section_names(&bin).iter().any(|s| s == ".debug_info"),
            "the debug build carries debug info despite `debug = false`: {:?}",
            elf_section_names(&bin)
        );
        assert!(
            !crate_dir.join("src/main.dbg").exists(),
            "no src/main.dbg artifact may be written into the crate source tree"
        );

        let tool_bin =
            build_rust_debug_binary(&tool_rs, &cache, &[("CARGO_TARGET_DIR", &target_dir)])
                .expect("cargo build --bin tool must succeed")
                .binary;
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
            .expect("loose edition 2021 file must compile with rustc")
            .binary;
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

    /// The section names of the 64-bit little-endian ELF program `bin`.
    #[cfg(all(
        target_os = "linux",
        target_endian = "little",
        target_pointer_width = "64"
    ))]
    fn elf_section_names(bin: &Path) -> Vec<String> {
        let b = std::fs::read(bin).unwrap();
        assert_eq!(&b[..4], b"\x7fELF", "{} is an ELF program", bin.display());
        let u16_at = |o: usize| usize::from(u16::from_le_bytes([b[o], b[o + 1]]));
        let u32_at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap()) as usize;
        let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap()) as usize;
        // e_shoff, e_shentsize, e_shnum and e_shstrndx; then each section
        // header's sh_name, and the name table's sh_offset.
        let (shoff, shentsize, shnum, shstrndx) =
            (u64_at(0x28), u16_at(0x3a), u16_at(0x3c), u16_at(0x3e));
        let header = |i: usize| shoff + i * shentsize;
        let names = u64_at(header(shstrndx) + 0x18);
        (0..shnum)
            .map(|i| {
                let start = names + u32_at(header(i));
                let len = b[start..].iter().position(|&c| c == 0).unwrap();
                String::from_utf8_lossy(&b[start..start + len]).into_owned()
            })
            .collect()
    }
}
