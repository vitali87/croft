//! Build-time compiler for the bundled `assets/extensions/*/extension.toml`
//! manifests.
//!
//! Invoked by `build.rs` to parse and validate every bundled manifest at
//! compile time and emit `$OUT_DIR/bundled_manifests.rs`, which constructs each
//! [`ExtensionManifest`](crate::ext_manifest::ExtensionManifest) directly from
//! Rust struct literals. This removes all runtime TOML parsing and the startup
//! manifest-prewarm thread from the Frame 1 critical path while keeping the
//! declarative TOML files as the single source of truth.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use serde::Deserialize;

/// Relative paths of every bundled extension manifest in the exact order of
/// `crate::ext_manifest::BUNDLED_MANIFESTS`.
const BUNDLED_PATHS: &[&str] = &[
    "assets/extensions/core-languages/extension.toml",
    "assets/extensions/pdf/extension.toml",
    "assets/extensions/csv/extension.toml",
    "assets/extensions/vim/extension.toml",
    "assets/extensions/lsp-python/extension.toml",
    "assets/extensions/lsp-typescript/extension.toml",
    "assets/extensions/lsp-rust/extension.toml",
    "assets/extensions/lsp-go/extension.toml",
    "assets/extensions/lsp-yaml/extension.toml",
    "assets/extensions/lsp-json/extension.toml",
    "assets/extensions/lsp-html/extension.toml",
    "assets/extensions/lsp-css/extension.toml",
    "assets/extensions/lsp-angular/extension.toml",
    "assets/extensions/lsp-tailwindcss/extension.toml",
    "assets/extensions/lsp-bash/extension.toml",
    "assets/extensions/lsp-toml/extension.toml",
    "assets/extensions/lsp-cpp/extension.toml",
    "assets/extensions/lsp-lua/extension.toml",
    "assets/extensions/lsp-markdown/extension.toml",
    "assets/extensions/lsp-java/extension.toml",
    "assets/extensions/lsp-ruby/extension.toml",
    "assets/extensions/lsp-csharp/extension.toml",
    "assets/extensions/lsp-sql/extension.toml",
    "assets/extensions/lsp-docker/extension.toml",
    "assets/extensions/lsp-makefile/extension.toml",
    "assets/extensions/dap-python/extension.toml",
    "assets/extensions/dap-lldb/extension.toml",
    "assets/extensions/dap-js/extension.toml",
    "assets/extensions/dap-go/extension.toml",
    "assets/extensions/dap-dotnet/extension.toml",
    "assets/extensions/test-cargo/extension.toml",
    "assets/extensions/test-vitest/extension.toml",
    "assets/extensions/test-jest/extension.toml",
    "assets/extensions/test-node/extension.toml",
    "assets/extensions/test-mocha/extension.toml",
    "assets/extensions/test-pytest/extension.toml",
    "assets/extensions/test-go/extension.toml",
    "assets/extensions/test-dotnet/extension.toml",
    "assets/extensions/themes/extension.toml",
];

#[derive(Deserialize)]
struct Manifest {
    id: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    builtin: bool,
    #[serde(default)]
    hidden: bool,
    api_version: u32,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    languages: Vec<LanguageDecl>,
    #[serde(default)]
    language_servers: Vec<LanguageServerDecl>,
    #[serde(default)]
    themes: Vec<ThemeDecl>,
    #[serde(default)]
    debug_adapters: Vec<DebugAdapterDecl>,
    #[serde(default)]
    test_runners: Vec<TestRunnerDecl>,
    #[serde(default)]
    mcp_servers: Vec<McpServerDecl>,
    #[serde(default)]
    commands: Vec<CommandDecl>,
    #[serde(default)]
    viewers: Vec<ViewerDecl>,
}

#[derive(Deserialize)]
struct ViewerDecl {
    id: String,
    label: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    extensions: Vec<String>,
    #[serde(default)]
    provision: Option<ProvisionDecl>,
}

#[derive(Deserialize)]
struct McpServerDecl {
    id: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    provision: Option<ProvisionDecl>,
    #[serde(default)]
    env: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct CommandDecl {
    id: String,
    title: String,
    server: String,
    tool: String,
    #[serde(default)]
    arg: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
}

#[derive(Deserialize)]
struct DebugAdapterDecl {
    id: String,
    label: String,
    kind: AdapterKindDecl,
    #[serde(default)]
    extensions: Vec<String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum AdapterKindDecl {
    Debugpy,
    Lldb,
    JsDebug,
    Delve,
    Netcoredbg,
}

#[derive(Deserialize)]
struct TestRunnerDecl {
    id: String,
    label: String,
    kind: RunnerKindDecl,
    #[serde(default)]
    markers: Vec<String>,
    #[serde(default)]
    package_deps: Vec<String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum RunnerKindDecl {
    Cargo,
    Pytest,
    Vitest,
    Jest,
    NodeTest,
    Mocha,
    Go,
    Codeql,
    Dotnet,
}

#[derive(Deserialize)]
struct ThemeDecl {
    id: String,
    label: String,
    background: String,
    accent: String,
    selection: String,
    search: String,
    button: String,
    #[serde(default)]
    gradient: bool,
    osk_key: String,
    osk_special: String,
    osk_armed: String,
    #[serde(default)]
    ansi: Vec<String>,
    #[serde(default)]
    tab_strip: String,
    #[serde(default)]
    tab_inactive: String,
    #[serde(default)]
    tab_active: String,
    #[serde(default)]
    tab_hover: String,
    #[serde(default)]
    tab_close_pill: String,
    #[serde(default)]
    syn_comment: String,
    #[serde(default)]
    syn_keyword: String,
    #[serde(default)]
    syn_string: String,
    #[serde(default)]
    syn_constant: String,
    #[serde(default)]
    syn_function: String,
    #[serde(default)]
    syn_type: String,
    #[serde(default)]
    syn_tag: String,
    #[serde(default)]
    syn_fg: String,
    #[serde(default)]
    high_contrast: bool,
    #[serde(default)]
    surfaces: bool,
    #[serde(default)]
    chrome: String,
    #[serde(default)]
    raised: String,
    #[serde(default)]
    hairline: String,
    #[serde(default)]
    fg_muted: String,
    #[serde(default)]
    ambient_glow: bool,
    #[serde(default)]
    glow_top_left: String,
    #[serde(default)]
    glow_bottom_right: String,
}

#[derive(Deserialize)]
struct LanguageDecl {
    id: String,
    #[serde(default)]
    extensions: Vec<String>,
    #[serde(default)]
    filenames: Vec<String>,
    #[serde(default)]
    first_line: Option<String>,
    #[serde(default)]
    root_markers: Vec<String>,
    #[serde(default)]
    family: Option<String>,
}

#[derive(Deserialize)]
struct LanguageServerDecl {
    name: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    languages: Vec<String>,
    #[serde(default)]
    priority: i64,
    #[serde(default)]
    additive: bool,
    #[serde(default)]
    workspace_markers: Vec<String>,
    #[serde(default)]
    package_deps: Vec<String>,
    #[serde(default)]
    provision: Option<ProvisionDecl>,
    #[serde(default)]
    initialization_options: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct ProvisionDecl {
    kind: ProvisionKind,
    #[serde(default)]
    package: Option<String>,
    #[serde(default)]
    version: Option<String>,
    bin: String,
    #[serde(default)]
    targets: BTreeMap<String, String>,
    #[serde(default)]
    archive: Option<ArchiveKindDecl>,
    #[serde(default)]
    bin_path: Option<String>,
    #[serde(default)]
    termux_pkg: Option<TermuxPkgDecl>,
    #[serde(default)]
    sha256: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ProvisionKind {
    Npm,
    Uv,
    Binary,
    Go,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum ArchiveKindDecl {
    Gz,
    Zip,
    #[serde(rename = "tar.xz")]
    TarXz,
    Raw,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum TermuxPkgDecl {
    Name(String),
    Flag(bool),
}

fn fnv1a_bytes(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Parse, validate, and code-generate `$OUT_DIR/bundled_manifests.rs` for all
/// bundled extension manifests under `manifest_dir`.
pub fn generate_bundled_manifests(manifest_dir: &Path, out_dir: &Path) {
    let target = out_dir.join("bundled_manifests.rs");
    let stamp_path = out_dir.join(".bundled_manifests.stamp");
    let mut stamp = String::from("manifests-v3\n");
    let mut sources: Vec<(&str, String)> = Vec::with_capacity(BUNDLED_PATHS.len());
    for &rel in BUNDLED_PATHS {
        let path = manifest_dir.join(rel);
        println!("cargo:rerun-if-changed={}", path.display());
        let src = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read bundled manifest {}: {e}", path.display()));
        writeln!(
            stamp,
            "{rel}:{}:{:016x}",
            src.len(),
            fnv1a_bytes(src.as_bytes())
        )
        .unwrap();
        sources.push((rel, src));
    }
    let gen_src = manifest_dir.join("src/ext_manifest/build_manifests.rs");
    if let Ok(bytes) = std::fs::read(&gen_src) {
        writeln!(stamp, "gen:{}:{:016x}", bytes.len(), fnv1a_bytes(&bytes)).unwrap();
    }
    if target.is_file()
        && std::fs::read_to_string(&stamp_path).ok().as_deref() == Some(stamp.as_str())
    {
        return;
    }
    // Remove the prior stamp before replacing the generated file so an
    // interrupted rebuild can never leave an old stamp authorizing partial
    // or mismatched output.
    let _ = std::fs::remove_file(&stamp_path);

    let mut out = String::with_capacity(64 * 1024);
    out.push_str("// @generated by src/ext_manifest/build_manifests.rs — do not edit by hand.\n");
    writeln!(
        out,
        "pub(super) const BUNDLED_CODEGEN_COUNT: usize = {};",
        BUNDLED_PATHS.len()
    )
    .unwrap();
    out.push_str(
        r#"struct RawTheme {
    id: &'static str,
    label: &'static str,
    background: &'static str,
    accent: &'static str,
    selection: &'static str,
    search: &'static str,
    button: &'static str,
    gradient: bool,
    osk_key: &'static str,
    osk_special: &'static str,
    osk_armed: &'static str,
    ansi: &'static [&'static str],
    tab_strip: &'static str,
    tab_inactive: &'static str,
    tab_active: &'static str,
    tab_hover: &'static str,
    tab_close_pill: &'static str,
    syn_comment: &'static str,
    syn_keyword: &'static str,
    syn_string: &'static str,
    syn_constant: &'static str,
    syn_function: &'static str,
    syn_type: &'static str,
    syn_tag: &'static str,
    syn_fg: &'static str,
    high_contrast: bool,
    surfaces: bool,
    chrome: &'static str,
    raised: &'static str,
    hairline: &'static str,
    fg_muted: &'static str,
    ambient_glow: bool,
    glow_top_left: &'static str,
    glow_bottom_right: &'static str,
}

impl RawTheme {
    fn to_decl(&self) -> ThemeDecl {
        ThemeDecl {
            id: String::from(self.id),
            label: String::from(self.label),
            background: String::from(self.background),
            accent: String::from(self.accent),
            selection: String::from(self.selection),
            search: String::from(self.search),
            button: String::from(self.button),
            gradient: self.gradient,
            osk_key: String::from(self.osk_key),
            osk_special: String::from(self.osk_special),
            osk_armed: String::from(self.osk_armed),
            ansi: self.ansi.iter().map(|&s| String::from(s)).collect(),
            tab_strip: String::from(self.tab_strip),
            tab_inactive: String::from(self.tab_inactive),
            tab_active: String::from(self.tab_active),
            tab_hover: String::from(self.tab_hover),
            tab_close_pill: String::from(self.tab_close_pill),
            syn_comment: String::from(self.syn_comment),
            syn_keyword: String::from(self.syn_keyword),
            syn_string: String::from(self.syn_string),
            syn_constant: String::from(self.syn_constant),
            syn_function: String::from(self.syn_function),
            syn_type: String::from(self.syn_type),
            syn_tag: String::from(self.syn_tag),
            syn_fg: String::from(self.syn_fg),
            high_contrast: self.high_contrast,
            surfaces: self.surfaces,
            chrome: String::from(self.chrome),
            raised: String::from(self.raised),
            hairline: String::from(self.hairline),
            fg_muted: String::from(self.fg_muted),
            ambient_glow: self.ambient_glow,
            glow_top_left: String::from(self.glow_top_left),
            glow_bottom_right: String::from(self.glow_bottom_right),
        }
    }
}

"#,
    );
    out.push_str(
        "pub(super) fn build_bundled_manifest(idx: usize) -> ExtensionManifest {\n    match idx {\n",
    );
    for idx in 0..BUNDLED_PATHS.len() {
        writeln!(out, "        {idx} => bundled_{idx}(),",).unwrap();
    }
    out.push_str(
        "        _ => unreachable!(\"invalid bundled manifest index {idx}\"),\n    }\n}\n\n",
    );

    for (idx, (rel, src)) in sources.iter().enumerate() {
        let m: Manifest = toml::from_str(src)
            .unwrap_or_else(|e| panic!("failed to parse bundled manifest {rel}: {e}"));
        validate_manifest(&m, rel);
        writeln!(out, "fn bundled_{idx}() -> ExtensionManifest {{").unwrap();
        emit_manifest(&mut out, &m);
        out.push_str("\n}\n\n");
    }

    // Avoid bumping mtime when the generated file is byte-identical so
    // incremental rebuilds skip unnecessary recompilation.
    if std::fs::read_to_string(&target).ok().as_deref() != Some(out.as_str()) {
        std::fs::write(&target, out).expect("write bundled_manifests.rs");
    }
    std::fs::write(&stamp_path, stamp).expect("write bundled_manifests stamp");
}

fn validate_manifest(m: &Manifest, rel: &str) {
    let id_ok = |id: &str| {
        !id.is_empty()
            && id != "."
            && id != ".."
            && !id
                .chars()
                .any(|c| c == '/' || c == '\\' || c.is_whitespace())
    };
    assert!(id_ok(&m.id), "{rel}: invalid extension id {:?}", m.id);
    for v in &m.viewers {
        assert!(id_ok(&v.id), "{rel}: invalid viewer id {:?}", v.id);
        assert!(
            !v.command.trim().is_empty(),
            "{rel}: viewer {:?} has empty command",
            v.id
        );
    }
    let check_prov = |p: &ProvisionDecl| {
        let runs = p.bin_path.as_deref().unwrap_or(&p.bin);
        let path = Path::new(runs);
        assert!(
            !runs.is_empty()
                && !path.is_absolute()
                && !runs.starts_with('\\')
                && !path.components().any(|c| {
                    matches!(
                        c,
                        std::path::Component::ParentDir | std::path::Component::Prefix(_)
                    )
                }),
            "{rel}: provisioned path {runs:?} escapes managed store"
        );
    };
    for v in &m.viewers {
        if let Some(p) = &v.provision {
            check_prov(p);
        }
    }
    for s in &m.mcp_servers {
        if let Some(p) = &s.provision {
            check_prov(p);
        }
    }
    for s in &m.language_servers {
        if let Some(p) = &s.provision {
            check_prov(p);
        }
    }
}

fn emit_str(out: &mut String, s: &str) {
    if s.is_empty() {
        out.push_str("String::new()");
    } else {
        write!(out, "String::from({s:?})").unwrap();
    }
}

fn emit_opt_str(out: &mut String, s: &Option<String>) {
    match s {
        None => out.push_str("None"),
        Some(v) => {
            out.push_str("Some(");
            emit_str(out, v);
            out.push(')');
        }
    }
}

fn emit_str_vec(out: &mut String, xs: &[String]) {
    if xs.is_empty() {
        out.push_str("Vec::new()");
        return;
    }
    out.push_str("vec![");
    for (i, x) in xs.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        emit_str(out, x);
    }
    out.push(']');
}

fn emit_str_map(out: &mut String, m: &BTreeMap<String, String>) {
    if m.is_empty() {
        out.push_str("BTreeMap::new()");
        return;
    }
    out.push_str("BTreeMap::from([");
    for (i, (k, v)) in m.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push('(');
        emit_str(out, k);
        out.push_str(", ");
        emit_str(out, v);
        out.push(')');
    }
    out.push_str("])");
}

fn emit_json(out: &mut String, v: &serde_json::Value) {
    match v {
        serde_json::Value::Null => out.push_str("serde_json::Value::Null"),
        serde_json::Value::Bool(b) => write!(out, "serde_json::Value::Bool({b})").unwrap(),
        serde_json::Value::Number(n) => {
            if let Some(u) = n.as_u64() {
                write!(
                    out,
                    "serde_json::Value::Number(serde_json::Number::from({u}u64))"
                )
                .unwrap();
            } else if let Some(i) = n.as_i64() {
                write!(
                    out,
                    "serde_json::Value::Number(serde_json::Number::from({i}i64))"
                )
                .unwrap();
            } else if let Some(f) = n.as_f64() {
                write!(
                    out,
                    "serde_json::Value::Number(serde_json::Number::from_f64({f:?}).unwrap())"
                )
                .unwrap();
            } else {
                panic!("unsupported JSON number {n}");
            }
        }
        serde_json::Value::String(s) => {
            out.push_str("serde_json::Value::String(");
            emit_str(out, s);
            out.push(')');
        }
        serde_json::Value::Array(arr) => {
            if arr.is_empty() {
                out.push_str("serde_json::Value::Array(Vec::new())");
            } else {
                out.push_str("serde_json::Value::Array(vec![");
                for (i, item) in arr.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    emit_json(out, item);
                }
                out.push_str("])");
            }
        }
        serde_json::Value::Object(map) => {
            out.push_str("serde_json::Value::Object({ let mut m = serde_json::Map::new(); ");
            for (k, val) in map {
                out.push_str("m.insert(");
                emit_str(out, k);
                out.push_str(", ");
                emit_json(out, val);
                out.push_str("); ");
            }
            out.push_str("m })");
        }
    }
}

fn emit_opt_provision(out: &mut String, p: &Option<ProvisionDecl>) {
    match p {
        None => out.push_str("None"),
        Some(p) => {
            out.push_str("Some(ProvisionDecl { kind: ");
            out.push_str(match p.kind {
                ProvisionKind::Npm => "ProvisionKind::Npm",
                ProvisionKind::Uv => "ProvisionKind::Uv",
                ProvisionKind::Binary => "ProvisionKind::Binary",
                ProvisionKind::Go => "ProvisionKind::Go",
            });
            out.push_str(", package: ");
            emit_opt_str(out, &p.package);
            out.push_str(", version: ");
            emit_opt_str(out, &p.version);
            out.push_str(", bin: ");
            emit_str(out, &p.bin);
            out.push_str(", targets: ");
            emit_str_map(out, &p.targets);
            out.push_str(", archive: ");
            match p.archive {
                None => out.push_str("None"),
                Some(a) => out.push_str(match a {
                    ArchiveKindDecl::Gz => "Some(ArchiveKindDecl::Gz)",
                    ArchiveKindDecl::Zip => "Some(ArchiveKindDecl::Zip)",
                    ArchiveKindDecl::TarXz => "Some(ArchiveKindDecl::TarXz)",
                    ArchiveKindDecl::Raw => "Some(ArchiveKindDecl::Raw)",
                }),
            }
            out.push_str(", bin_path: ");
            emit_opt_str(out, &p.bin_path);
            out.push_str(", termux_pkg: ");
            match &p.termux_pkg {
                None => out.push_str("None"),
                Some(TermuxPkgDecl::Name(s)) => {
                    out.push_str("Some(TermuxPkgDecl::Name(");
                    emit_str(out, s);
                    out.push_str("))");
                }
                Some(TermuxPkgDecl::Flag(b)) => {
                    write!(out, "Some(TermuxPkgDecl::Flag({b}))").unwrap();
                }
            }
            out.push_str(", sha256: ");
            emit_str_map(out, &p.sha256);
            out.push_str(" })");
        }
    }
}

fn emit_manifest(out: &mut String, m: &Manifest) {
    out.push_str("    ExtensionManifest {\n");
    out.push_str("        grammars: Vec::new(),\n");
    out.push_str("        id: ");
    emit_str(out, &m.id);
    out.push_str(",\n        name: ");
    emit_str(out, &m.name);
    out.push_str(",\n        description: ");
    emit_str(out, &m.description);
    writeln!(out, ",\n        builtin: {},", m.builtin).unwrap();
    writeln!(out, "        hidden: {},", m.hidden).unwrap();
    writeln!(out, "        api_version: {},", m.api_version).unwrap();
    writeln!(
        out,
        "        version: {:?}.map(str::to_string),",
        m.version.as_deref()
    )
    .unwrap();
    // A bundled extension is data: a program would have to ship inside croft.
    out.push_str("        runtime: None,\n");

    // languages
    if m.languages.is_empty() {
        out.push_str("        languages: Vec::new(),\n");
    } else {
        out.push_str("        languages: vec![\n");
        for l in &m.languages {
            out.push_str("            LanguageDecl { id: ");
            emit_str(out, &l.id);
            out.push_str(", extensions: ");
            emit_str_vec(out, &l.extensions);
            out.push_str(", filenames: ");
            emit_str_vec(out, &l.filenames);
            out.push_str(", first_line: ");
            emit_opt_str(out, &l.first_line);
            out.push_str(", root_markers: ");
            emit_str_vec(out, &l.root_markers);
            out.push_str(", family: ");
            emit_opt_str(out, &l.family);
            out.push_str(" },\n");
        }
        out.push_str("        ],\n");
    }

    // language_servers
    if m.language_servers.is_empty() {
        out.push_str("        language_servers: Vec::new(),\n");
    } else {
        out.push_str("        language_servers: vec![\n");
        for s in &m.language_servers {
            out.push_str("            LanguageServerDecl { name: ");
            emit_str(out, &s.name);
            out.push_str(", command: ");
            emit_str(out, &s.command);
            out.push_str(", args: ");
            emit_str_vec(out, &s.args);
            out.push_str(", language: ");
            emit_opt_str(out, &s.language);
            out.push_str(", languages: ");
            emit_str_vec(out, &s.languages);
            write!(out, ", priority: {}", s.priority).unwrap();
            write!(out, ", additive: {}", s.additive).unwrap();
            out.push_str(", workspace_markers: ");
            emit_str_vec(out, &s.workspace_markers);
            out.push_str(", package_deps: ");
            emit_str_vec(out, &s.package_deps);
            out.push_str(", provision: ");
            emit_opt_provision(out, &s.provision);
            out.push_str(", initialization_options: ");
            match &s.initialization_options {
                None => out.push_str("None"),
                Some(v) => {
                    out.push_str("Some(");
                    emit_json(out, v);
                    out.push(')');
                }
            }
            out.push_str(" },\n");
        }
        out.push_str("        ],\n");
    }

    // themes
    if m.themes.is_empty() {
        out.push_str("        themes: Vec::new(),\n");
    } else {
        out.push_str("        themes: {\n            const THEMES: &[RawTheme] = &[\n");
        for t in &m.themes {
            writeln!(
                out,
                "                RawTheme {{ id: {:?}, label: {:?}, background: {:?}, accent: {:?}, selection: {:?}, search: {:?}, button: {:?}, gradient: {}, osk_key: {:?}, osk_special: {:?}, osk_armed: {:?}, ansi: &{:?}, tab_strip: {:?}, tab_inactive: {:?}, tab_active: {:?}, tab_hover: {:?}, tab_close_pill: {:?}, syn_comment: {:?}, syn_keyword: {:?}, syn_string: {:?}, syn_constant: {:?}, syn_function: {:?}, syn_type: {:?}, syn_tag: {:?}, syn_fg: {:?}, high_contrast: {}, surfaces: {}, chrome: {:?}, raised: {:?}, hairline: {:?}, fg_muted: {:?}, ambient_glow: {}, glow_top_left: {:?}, glow_bottom_right: {:?} }},",
                t.id,
                t.label,
                t.background,
                t.accent,
                t.selection,
                t.search,
                t.button,
                t.gradient,
                t.osk_key,
                t.osk_special,
                t.osk_armed,
                t.ansi,
                t.tab_strip,
                t.tab_inactive,
                t.tab_active,
                t.tab_hover,
                t.tab_close_pill,
                t.syn_comment,
                t.syn_keyword,
                t.syn_string,
                t.syn_constant,
                t.syn_function,
                t.syn_type,
                t.syn_tag,
                t.syn_fg,
                t.high_contrast,
                t.surfaces,
                t.chrome,
                t.raised,
                t.hairline,
                t.fg_muted,
                t.ambient_glow,
                t.glow_top_left,
                t.glow_bottom_right,
            )
            .unwrap();
        }
        out.push_str(
            "            ];\n            THEMES.iter().map(RawTheme::to_decl).collect()\n        },\n",
        );
    }

    // debug_adapters
    if m.debug_adapters.is_empty() {
        out.push_str("        debug_adapters: Vec::new(),\n");
    } else {
        out.push_str("        debug_adapters: vec![\n");
        for d in &m.debug_adapters {
            out.push_str("            DebugAdapterDecl { id: ");
            emit_str(out, &d.id);
            out.push_str(", label: ");
            emit_str(out, &d.label);
            out.push_str(", kind: ");
            out.push_str(match d.kind {
                AdapterKindDecl::Debugpy => "AdapterKindDecl::Debugpy",
                AdapterKindDecl::Lldb => "AdapterKindDecl::Lldb",
                AdapterKindDecl::JsDebug => "AdapterKindDecl::JsDebug",
                AdapterKindDecl::Delve => "AdapterKindDecl::Delve",
                AdapterKindDecl::Netcoredbg => "AdapterKindDecl::Netcoredbg",
            });
            out.push_str(", extensions: ");
            emit_str_vec(out, &d.extensions);
            out.push_str(" },\n");
        }
        out.push_str("        ],\n");
    }

    // test_runners
    if m.test_runners.is_empty() {
        out.push_str("        test_runners: Vec::new(),\n");
    } else {
        out.push_str("        test_runners: vec![\n");
        for r in &m.test_runners {
            out.push_str("            TestRunnerDecl { id: ");
            emit_str(out, &r.id);
            out.push_str(", label: ");
            emit_str(out, &r.label);
            out.push_str(", kind: ");
            out.push_str(match r.kind {
                RunnerKindDecl::Cargo => "RunnerKindDecl::Cargo",
                RunnerKindDecl::Pytest => "RunnerKindDecl::Pytest",
                RunnerKindDecl::Vitest => "RunnerKindDecl::Vitest",
                RunnerKindDecl::Jest => "RunnerKindDecl::Jest",
                RunnerKindDecl::NodeTest => "RunnerKindDecl::NodeTest",
                RunnerKindDecl::Mocha => "RunnerKindDecl::Mocha",
                RunnerKindDecl::Go => "RunnerKindDecl::Go",
                RunnerKindDecl::Codeql => "RunnerKindDecl::Codeql",
                RunnerKindDecl::Dotnet => "RunnerKindDecl::Dotnet",
            });
            out.push_str(", markers: ");
            emit_str_vec(out, &r.markers);
            out.push_str(", package_deps: ");
            emit_str_vec(out, &r.package_deps);
            out.push_str(" },\n");
        }
        out.push_str("        ],\n");
    }

    // mcp_servers
    if m.mcp_servers.is_empty() {
        out.push_str("        mcp_servers: Vec::new(),\n");
    } else {
        out.push_str("        mcp_servers: vec![\n");
        for s in &m.mcp_servers {
            out.push_str("            McpServerDecl { id: ");
            emit_str(out, &s.id);
            out.push_str(", command: ");
            emit_str(out, &s.command);
            out.push_str(", args: ");
            emit_str_vec(out, &s.args);
            out.push_str(", provision: ");
            emit_opt_provision(out, &s.provision);
            out.push_str(", env: ");
            emit_str_map(out, &s.env);
            out.push_str(" },\n");
        }
        out.push_str("        ],\n");
    }

    // commands
    if m.commands.is_empty() {
        out.push_str("        commands: Vec::new(),\n");
    } else {
        out.push_str("        commands: vec![\n");
        for c in &m.commands {
            out.push_str("            CommandDecl { id: ");
            emit_str(out, &c.id);
            out.push_str(", title: ");
            emit_str(out, &c.title);
            out.push_str(", server: ");
            emit_str(out, &c.server);
            out.push_str(", tool: ");
            emit_str(out, &c.tool);
            out.push_str(", arg: ");
            emit_opt_str(out, &c.arg);
            out.push_str(", prompt: ");
            emit_opt_str(out, &c.prompt);
            out.push_str(" },\n");
        }
        out.push_str("        ],\n");
    }

    // viewers
    if m.viewers.is_empty() {
        out.push_str("        viewers: Vec::new(),\n");
    } else {
        out.push_str("        viewers: vec![\n");
        for v in &m.viewers {
            out.push_str("            ViewerDecl { id: ");
            emit_str(out, &v.id);
            out.push_str(", label: ");
            emit_str(out, &v.label);
            out.push_str(", command: ");
            emit_str(out, &v.command);
            out.push_str(", args: ");
            emit_str_vec(out, &v.args);
            out.push_str(", extensions: ");
            emit_str_vec(out, &v.extensions);
            out.push_str(", provision: ");
            emit_opt_provision(out, &v.provision);
            out.push_str(" },\n");
        }
        out.push_str("        ],\n");
    }

    out.push_str("    }");
}
