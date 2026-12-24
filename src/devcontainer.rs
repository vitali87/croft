//! Dev Containers (#617): `croft devcontainer [path] --config <name>`.
//!
//! Reads the workspace's `.devcontainer/devcontainer.json` (or
//! `.devcontainer.json`). A workspace with several configs keeps each in
//! `.devcontainer/<name>/devcontainer.json`. `--config <name>` selects one
//! (`list_configs`). With none given, the only config is used, or the names
//! are listed. It builds or
//! pulls the image, starts a container with the workspace mounted, runs
//! `postCreateCommand` once, installs a croft binary into it the way
//! `croft <host>` provisions a remote (a static musl cross-build when the
//! toolchain is there), syncs user settings, then runs `postAttachCommand`
//! before opening croft on this terminal.
//!
//! The container is labelled with the workspace path, the config name and a
//! hash of the config, so the next run reattaches to that config's container
//! (starting it if stopped) instead of creating another. An edited config is
//! only reported (#1110): replacing the container is `--rebuild`'s job, since
//! it throws away everything made inside it, and kills a croft still running
//! there with its unsaved edits.
//!
//! Supported keys: `image`, `build` (`dockerfile`, `context`, `args`),
//! `initializeCommand`, `mounts`, `forwardPorts`, `postCreateCommand`, `postAttachCommand`,
//! plus `workspaceFolder`, `workspaceMount`, `containerEnv`, `containerUser`, `remoteUser`,
//! `updateRemoteUserUID` and `runArgs`. Features and Compose are not.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub(crate) mod config;

/// Where the binary goes inside the container.
const CONTAINER_BINARY: &str = "/usr/local/bin/croft";
/// Label naming the workspace a container belongs to.
const WORKSPACE_LABEL: &str = "croft.devcontainer";
/// Label naming which config it is. See `list_configs`.
const ID_LABEL: &str = "croft.devcontainer.id";
/// Id of `.devcontainer/devcontainer.json`.
const FLAT_CONFIG_ID: &str = "single/folder";
/// Id of `.devcontainer.json` at the workspace root.
const ROOT_CONFIG_ID: &str = "single/file";
/// Label holding the hash of the config the container was made from.
const CONFIG_LABEL: &str = "croft.devcontainer.config";

/// One `devcontainer.json` in a workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigFile {
    /// See `list_configs`.
    pub id: String,
    pub path: PathBuf,
}

/// Every dev container config in `root`, in id order.
pub fn list_configs(root: &Path) -> Vec<ConfigFile> {
    let flat = [
        root.join(".devcontainer").join("devcontainer.json"),
        root.join(".devcontainer.json"),
    ];
    let flats: Vec<PathBuf> = flat.into_iter().filter(|p| p.is_file()).collect();
    let mut named = Vec::new();
    if let Ok(rd) = std::fs::read_dir(root.join(".devcontainer")) {
        for ent in rd.flatten() {
            if !ent.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let path = ent.path().join("devcontainer.json");
            if path.is_file()
                && let Some(id) = ent.file_name().to_str()
            {
                named.push(ConfigFile {
                    id: id.to_string(),
                    path,
                });
            }
        }
    }
    let mut out: Vec<ConfigFile> = flats
        .into_iter()
        .map(|path| {
            let id = if path.ends_with(".devcontainer.json") && path.parent() == Some(root) {
                String::from(ROOT_CONFIG_ID)
            } else {
                String::from(FLAT_CONFIG_ID)
            };
            ConfigFile { id, path }
        })
        .chain(named)
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// The config `name` asks for, or the only one when `name` is absent.
pub fn resolve_config(root: &Path, name: Option<&str>) -> Result<ConfigFile> {
    let configs = list_configs(root);
    if configs.is_empty() {
        bail!(
            "no .devcontainer/devcontainer.json, .devcontainer/<name>/devcontainer.json \
             or .devcontainer.json in {}",
            root.display()
        );
    }
    match name {
        None if configs.len() == 1 => Ok(configs.into_iter().next().unwrap()),
        None => bail!(
            "{}",
            config_choices(
                "several dev containers; pass --config with one of",
                &configs
            )
        ),
        Some(want) => {
            let hits: Vec<_> = configs.iter().filter(|c| c.id == want).cloned().collect();
            match hits.len() {
                1 => Ok(hits.into_iter().next().unwrap()),
                0 => bail!(
                    "{}",
                    config_choices(
                        &format!("no dev container named `{want}`; pass --config with one of"),
                        &configs
                    )
                ),
                _ => bail!(
                    "more than one dev container is named `{want}`:\n{}",
                    hits.iter()
                        .map(|c| format!("  {}", c.path.display()))
                        .collect::<Vec<_>>()
                        .join("\n")
                ),
            }
        }
    }
}

/// `id - <json name>` lines, the json `name` omitted when it matches the id
/// or the file does not parse.
fn config_choices(head: &str, configs: &[ConfigFile]) -> String {
    let mut out = format!("{head}:");
    for c in configs {
        let id = &c.id;
        match display_name(&c.path) {
            Some(title) if title != c.id => out.push_str(&format!("\n  {id} - {title}")),
            _ => out.push_str(&format!("\n  {id}")),
        }
    }
    out
}

/// An unlabelled container (made before configs had ids) belongs to a flat
/// file only. The flat `.devcontainer/devcontainer.json` owns it whenever
/// that file exists; `.devcontainer.json` owns it only when it is the only
/// flat file. A folder named `default` never does.
fn reuses_unlabelled_container(root: &Path, config: &ConfigFile) -> bool {
    let primary = root.join(".devcontainer").join("devcontainer.json");
    if config.path == primary {
        return true;
    }
    config.path == root.join(".devcontainer.json") && !primary.is_file()
}

fn display_name(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let v: Value = serde_json::from_str(&crate::jsonc::strip_jsonc(&text)).ok()?;
    let name = v.get("name").and_then(Value::as_str)?.trim();
    (!name.is_empty()).then(|| name.to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Image(String),
    Build {
        dockerfile: PathBuf,
        context: PathBuf,
        args: Vec<(String, String)>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevContainer {
    pub source: Source,
    /// `--mount` values, variables already substituted.
    pub mounts: Vec<String>,
    /// `-p` values.
    pub ports: Vec<String>,
    /// Host commands run before Docker on each invocation.
    pub initialize: Vec<Vec<String>>,
    /// Commands run once after the container is created, each an argv.
    pub post_create: Vec<Vec<String>>,
    /// Expanded at attach time using the running container's workspace folder.
    pub post_attach: Vec<Vec<String>>,
    pub workspace_folder: String,
    pub workspace_mount: String,
    pub env: Vec<(String, String)>,
    /// The user attached sessions and commands run as (`docker exec -u`).
    /// Defaults to the container's own user.
    pub remote_user: Option<String>,
    /// The user the container's processes run as (`docker run -u`).
    pub container_user: Option<String>,
    pub update_remote_user_uid: bool,
    pub run_args: Vec<String>,
}

/// Expand `${localWorkspaceFolder}`, `${localWorkspaceFolderBasename}`,
/// `${containerWorkspaceFolder}` and `${localEnv:NAME}`.
fn substitute(
    s: &str,
    root: &Path,
    container_ws: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let Some(len) = rest[start..].find('}') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let var = &rest[start + 2..start + len];
        let value = match var {
            "localWorkspaceFolder" => Some(root.display().to_string()),
            "localWorkspaceFolderBasename" => Some(basename(root)),
            "containerWorkspaceFolder" => Some(container_ws.to_string()),
            _ => var.strip_prefix("localEnv:").map(|name| {
                let (name, default) = name.split_once(':').unwrap_or((name, ""));
                env(name).unwrap_or_else(|| default.to_string())
            }),
        };
        match value {
            Some(v) => out.push_str(&v),
            None => out.push_str(&rest[start..start + len + 1]),
        }
        rest = &rest[start + len + 1..];
    }
    out.push_str(rest);
    out
}

fn basename(root: &Path) -> String {
    root.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| String::from("workspace"))
}

/// A lifecycle command as argvs: a string runs through `sh -c`, an array is
/// an argv, an object is several of either, run in key order.
fn commands(v: &Value) -> Vec<Vec<String>> {
    match v {
        Value::String(s) if !s.trim().is_empty() => {
            vec![vec!["sh".into(), "-c".into(), s.clone()]]
        }
        Value::Array(a) => {
            let argv: Vec<String> = a
                .iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect();
            if argv.is_empty() { vec![] } else { vec![argv] }
        }
        Value::Object(m) => m.values().flat_map(commands).collect(),
        _ => vec![],
    }
}

/// Parse `text` (JSONC) read from `config` for workspace `root`.
pub fn parse(
    text: &str,
    config: &Path,
    root: &Path,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<DevContainer> {
    let v: Value = serde_json::from_str(&crate::jsonc::strip_jsonc(text))
        .with_context(|| format!("parsing {}", config.display()))?;
    let dir = config.parent().unwrap_or(root);
    let str_of = |key: &str| v.get(key).and_then(Value::as_str);

    let workspace_folder = str_of("workspaceFolder")
        .map(|s| substitute(s, root, "", env))
        .unwrap_or_else(|| format!("/workspaces/{}", basename(root)));
    let sub = |s: &str| substitute(s, root, &workspace_folder, env);

    let build = v.get("build");
    let dockerfile = build
        .and_then(|b| b.get("dockerfile"))
        .and_then(Value::as_str)
        .or_else(|| str_of("dockerFile"));
    let source = if let Some(dockerfile) = dockerfile {
        let context = build
            .and_then(|b| b.get("context"))
            .and_then(Value::as_str)
            .unwrap_or(".");
        let args = build
            .and_then(|b| b.get("args"))
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), sub(v))))
                    .collect()
            })
            .unwrap_or_default();
        Source::Build {
            dockerfile: dir.join(dockerfile),
            context: dir.join(context),
            args,
        }
    } else if let Some(image) = str_of("image") {
        Source::Image(sub(image))
    } else {
        bail!(
            "{} names neither `image` nor `build.dockerfile`",
            config.display()
        );
    };

    let mounts = v
        .get("mounts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|m| match m {
            Value::String(s) => Some(sub(s)),
            Value::Object(o) => {
                let field = |k: &str| o.get(k).and_then(Value::as_str).map(sub);
                let target = field("target")?;
                let kind = field("type").unwrap_or_else(|| String::from("bind"));
                Some(match field("source") {
                    Some(source) => format!(
                        "type={kind},{},{}",
                        mount_field("source", &source),
                        mount_field("target", &target)
                    ),
                    None => format!("type={kind},{}", mount_field("target", &target)),
                })
            }
            _ => None,
        })
        .collect();

    // A port that is a number (or a numeric string) is published on the
    // loopback interface; `"service:port"` entries name Compose services,
    // which croft doesn't run.
    let ports = v
        .get("forwardPorts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| match p {
            Value::Number(n) => n.as_u64(),
            Value::String(s) => s.parse().ok(),
            _ => None,
        })
        .filter(|p| (1..=65535).contains(p))
        .map(|p| format!("127.0.0.1:{p}:{p}"))
        .collect();

    let workspace_mount = str_of("workspaceMount").map(sub).unwrap_or_else(|| {
        format!(
            "type=bind,{},{}",
            mount_field("source", &root.display().to_string()),
            mount_field("target", &workspace_folder)
        )
    });

    Ok(DevContainer {
        source,
        mounts,
        ports,
        initialize: v
            .get("initializeCommand")
            .map(commands)
            .unwrap_or_default()
            .into_iter()
            .map(|argv| argv.into_iter().map(|arg| sub(&arg)).collect())
            .collect(),
        post_create: v.get("postCreateCommand").map(commands).unwrap_or_default(),
        post_attach: v.get("postAttachCommand").map(commands).unwrap_or_default(),
        env: v
            .get("containerEnv")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), sub(v))))
                    .collect()
            })
            .unwrap_or_default(),
        remote_user: str_of("remoteUser").map(sub),
        container_user: str_of("containerUser").map(sub),
        update_remote_user_uid: v
            .get("updateRemoteUserUID")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        run_args: v
            .get("runArgs")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|a| a.as_str().map(sub))
            .collect(),
        workspace_folder,
        workspace_mount,
    })
}

/// `key=value` for a docker `--mount` spec, CSV-quoted when the value has
/// a comma or a quote: docker splits the spec as CSV, so `/home/u/a,b`
/// would otherwise read as a stray field `b` and the run would fail.
fn mount_field(key: &str, value: &str) -> String {
    if value.contains([',', '"']) {
        format!("\"{key}={}\"", value.replace('"', "\"\""))
    } else {
        format!("{key}={value}")
    }
}

/// FNV-1a, hex: a stable short id for a path or a config.
fn hash(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// The tag a `build` config's image gets. `id` keeps two configs in one
/// workspace from sharing a tag.
fn image_tag(root: &Path, id: &str) -> String {
    format!(
        "croft-devcontainer-{}",
        &hash(&format!("{}\0{id}", root.display()))[..12]
    )
}

/// `docker build` arguments for a `build` config, `None` for an `image`.
fn build_args(
    dc: &DevContainer,
    root: &Path,
    id: &str,
    pull: PullPolicy,
    platform: Option<&str>,
) -> Option<Vec<String>> {
    let Source::Build {
        dockerfile,
        context,
        args,
    } = &dc.source
    else {
        return None;
    };
    let mut out = vec![
        "build".to_string(),
        "-t".into(),
        image_tag(root, id),
        "-f".into(),
        dockerfile.display().to_string(),
    ];
    if pull == PullPolicy::Always {
        out.push("--pull".into());
    }
    out.extend(platform_args(platform).map(str::to_owned));
    for (k, v) in args {
        out.push("--build-arg".into());
        out.push(format!("{k}={v}"));
    }
    out.push(context.display().to_string());
    Some(out)
}

/// `docker run` arguments that create the container.
pub fn run_args(dc: &DevContainer, root: &Path, id: &str, config_hash: &str) -> Vec<String> {
    let image = match &dc.source {
        Source::Image(i) => i.clone(),
        Source::Build { .. } => image_tag(root, id),
    };
    let mut out = vec![
        "run".to_string(),
        "-d".into(),
        "--init".into(),
        "--label".into(),
        format!("{WORKSPACE_LABEL}={}", root.display()),
        "--label".into(),
        format!("{ID_LABEL}={id}"),
        "--label".into(),
        format!("{CONFIG_LABEL}={config_hash}"),
        "--mount".into(),
        dc.workspace_mount.clone(),
        "-w".into(),
        dc.workspace_folder.clone(),
    ];
    if let Some(user) = &dc.container_user {
        out.push("-u".into());
        out.push(user.clone());
    }
    for m in &dc.mounts {
        out.push("--mount".into());
        out.push(m.clone());
    }
    for p in &dc.ports {
        out.push("-p".into());
        out.push(p.clone());
    }
    for (k, v) in &dc.env {
        out.push("-e".into());
        out.push(format!("{k}={v}"));
    }
    out.extend(dc.run_args.iter().cloned());
    // Keep the container alive between attaches regardless of the image's
    // own command.
    out.extend([
        "--entrypoint".into(),
        "sh".into(),
        image,
        "-c".into(),
        "trap 'exit 0' TERM; while :; do sleep 3600 & wait $!; done".into(),
    ]);
    out
}

/// Linux bind mounts expose the caller's numeric ownership inside the container.
fn host_ids(dc: &DevContainer) -> Option<(u32, u32)> {
    #[cfg(target_os = "linux")]
    if dc.update_remote_user_uid {
        // SAFETY: these getters take no arguments and cannot fail.
        return Some(unsafe { (libc::getuid(), libc::getgid()) });
    }
    let _ = dc;
    None
}

/// The named account in a Docker USER specification that Croft can remap.
fn remap_account(user: &str) -> Option<&str> {
    let name = user.split(':').next()?;
    (!name.is_empty() && name != "root" && !name.bytes().all(|b| b.is_ascii_digit()))
        .then_some(name)
}

/// A numeric group in any run, exec, or image USER stays fixed across a remap.
fn has_pinned_gid(
    remote_user: Option<&str>,
    container_user: Option<&str>,
    image_user: &str,
) -> bool {
    [remote_user, container_user, Some(image_user)]
        .into_iter()
        .flatten()
        .filter_map(|user| user.split_once(':'))
        .any(|(_, group)| !group.is_empty() && group.bytes().all(|b| b.is_ascii_digit()))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PullPolicy {
    Always,
    #[default]
    Missing,
    Never,
}

/// Docker consumes the next argument for a value-taking option even when the
/// value looks like a flag (for example, `--label --pull=always`).
fn run_option_takes_value(arg: &str) -> bool {
    if let Some(name) = arg.strip_prefix("--") {
        return !name.contains('=')
            && !matches!(
                name,
                "detach"
                    | "disable-content-trust"
                    | "help"
                    | "init"
                    | "interactive"
                    | "no-healthcheck"
                    | "oom-kill-disable"
                    | "privileged"
                    | "publish-all"
                    | "quiet"
                    | "read-only"
                    | "rm"
                    | "sig-proxy"
                    | "tty"
                    | "use-api-socket"
            );
    }
    // Short switches can be grouped, and a value can follow in the same token.
    short_value_option(arg).is_some_and(|option| option.len() == 1)
}

/// The first value-taking short switch consumes the rest of its token or the next argument.
fn short_value_option(arg: &str) -> Option<&str> {
    let short = arg.strip_prefix('-')?;
    if short.starts_with('-') {
        return None;
    }
    short
        .find(|c: char| !"diPqt".contains(c))
        .map(|i| &short[i..])
}

fn platform_args(platform: Option<&str>) -> impl Iterator<Item = &str> {
    platform.into_iter().flat_map(|value| ["--platform", value])
}

#[derive(Default)]
struct UidImageOptions {
    pull: PullPolicy,
    platform: Option<String>,
    user: Option<String>,
    content_trust: bool,
    run_args: Vec<String>,
}

// Docker's bool flags and DOCKER_CONTENT_TRUST use Go's strconv.ParseBool.
fn docker_bool(value: &str) -> Option<bool> {
    match value {
        "1" | "t" | "T" | "true" | "TRUE" | "True" => Some(true),
        "0" | "f" | "F" | "false" | "FALSE" | "False" => Some(false),
        _ => None,
    }
}

/// The base consumes the pull policy. Other options stay on the final docker run.
fn uid_image_options(mut args: &[String], trust_env: &str) -> Result<UidImageOptions> {
    let mut options = UidImageOptions {
        content_trust: !trust_env.is_empty() && docker_bool(trust_env) != Some(false),
        ..Default::default()
    };
    while let Some((arg, rest)) = args.split_first() {
        if arg == "--" || !arg.starts_with('-') {
            options.run_args.extend_from_slice(args);
            break;
        }
        // pflag accepts -u value, -u=value, -uvalue, and a grouped form such as -itu1000.
        let (name, inline) = match short_value_option(arg).and_then(|s| s.strip_prefix('u')) {
            Some("") => ("--user", None),
            Some(s) => ("--user", Some(s.strip_prefix('=').unwrap_or(s))),
            None => arg
                .split_once('=')
                .map_or((arg.as_str(), None), |(k, v)| (k, Some(v))),
        };
        let mut count = 1;
        match name {
            "--pull" | "--user" | "--platform" => {
                let value = match inline {
                    Some(v) => v,
                    None => {
                        count = 2;
                        rest.first()
                            .with_context(|| format!("{name} requires a value in runArgs"))?
                            .as_str()
                    }
                };
                match name {
                    "--user" => options.user = Some(value.to_owned()),
                    "--platform" => {
                        options.platform = (!value.is_empty()).then(|| value.to_owned())
                    }
                    _ => {
                        options.pull = match value {
                            "always" => PullPolicy::Always,
                            "missing" => PullPolicy::Missing,
                            "never" => PullPolicy::Never,
                            _ => bail!(
                                "invalid --pull value in runArgs: {value:?} (expected always, missing, or never)"
                            ),
                        }
                    }
                }
            }
            "--disable-content-trust" => {
                options.content_trust = !docker_bool(inline.unwrap_or("true"))
                    .context("invalid --disable-content-trust boolean in runArgs")?;
            }
            _ if !rest.is_empty() && run_option_takes_value(arg) => count = 2,
            _ => {}
        }
        if name != "--pull" {
            options.run_args.extend_from_slice(&args[..count]);
        }
        args = &args[count..];
    }
    Ok(options)
}

fn inspect_base_user<'a>(
    source: &'a Source,
    built_tag: &'a str,
    pull: PullPolicy,
    platform: Option<&str>,
    mut docker_out: impl FnMut(&[&str]) -> Result<String>,
) -> Result<(&'a str, Option<String>)> {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct ImageConfig {
        #[serde(default)]
        user: String,
        on_build: Option<Vec<String>>,
    }
    let (base, pull) = match source {
        Source::Image(image) => (image.as_str(), pull),
        Source::Build { .. } => (built_tag, PullPolicy::Never),
    };
    let mut pull_args = vec!["pull"];
    pull_args.extend(platform_args(platform));
    pull_args.push(base);
    if pull == PullPolicy::Always {
        docker_out(&pull_args)?;
    }
    let mut inspect = vec!["image", "inspect", "-f", "{{json .Config}}"];
    inspect.extend(platform_args(platform));
    inspect.push(base);
    let config = match docker_out(&inspect) {
        Err(_) if pull == PullPolicy::Missing => {
            docker_out(&pull_args)?;
            docker_out(&inspect)?
        }
        result => result?,
    };
    let config: ImageConfig =
        serde_json::from_str(&config).context("reading Docker image config")?;
    if config.on_build.is_some_and(|triggers| !triggers.is_empty()) {
        step(&format!(
            "skipping UID mapping for {base}: the image declares ONBUILD triggers"
        ));
        return Ok((base, None));
    }
    Ok((base, Some(config.user)))
}

fn prepare_image(dc: &mut DevContainer, root: &Path, id: &str, config_hash: &str) -> Result<()> {
    let ids = host_ids(dc).filter(|(uid, _)| *uid != 0);
    let options = if ids.is_some() {
        let trust = std::env::var_os("DOCKER_CONTENT_TRUST").unwrap_or_default();
        uid_image_options(&dc.run_args, &trust.to_string_lossy())?
    } else {
        UidImageOptions::default()
    };
    // runArgs follow the generated -u, so the last explicit run user wins.
    let container_user = options
        .user
        .as_deref()
        .or(dc.container_user.as_deref())
        .filter(|u| !u.is_empty());
    let configured_user = dc.remote_user.as_deref().or(container_user);
    let ids = ids.filter(|_| {
        !options.content_trust && configured_user.is_none_or(|user| remap_account(user).is_some())
    });
    let (pull, platform) = if ids.is_some() {
        dc.run_args = options.run_args;
        (options.pull, options.platform.as_deref())
    } else {
        // A trusted run verifies the original reference with Docker's own pull policy.
        (PullPolicy::Missing, None)
    };
    let tag = image_tag(root, id);
    if let Some(args) = build_args(dc, root, id, pull, platform) {
        step("building the image");
        let status = docker(&args)?;
        if !status.success() {
            bail!("docker build exited with {status}");
        }
    }
    let Some(ids) = ids else {
        return Ok(());
    };
    let (base, Some(image_user)) = inspect_base_user(&dc.source, &tag, pull, platform, docker_out)?
    else {
        return Ok(());
    };
    let Some(user) = remap_account(configured_user.unwrap_or(&image_user)) else {
        return Ok(());
    };
    let uid_tag = format!("{tag}-uid-{config_hash}");
    let host_gid = if has_pinned_gid(dc.remote_user.as_deref(), container_user, &image_user) {
        String::new()
    } else {
        ids.1.to_string()
    };
    build_uid_image(
        base,
        &uid_tag,
        user,
        &image_user,
        container_user.unwrap_or_default(),
        (ids.0, &host_gid),
        platform,
    )?;
    dc.source = Source::Image(uid_tag);
    Ok(())
}

/// Restore the base USER even when remoteUser selects another account for remapping.
fn build_uid_image(
    base: &str,
    tag: &str,
    user: &str,
    image_user: &str,
    container_user: &str,
    (uid, host_gid): (u32, &str),
    platform: Option<&str>,
) -> Result<()> {
    use std::io::Write;

    let mut child = crate::proc::command("docker")
        .args(["build", "-t", tag])
        .args(platform_args(platform))
        .args([
            "--build-arg",
            &format!("BASE={base}"),
            "--build-arg",
            &format!("ACCOUNT={user}"),
            "--build-arg",
            &format!("CONTAINER_USER={container_user}"),
            "--build-arg",
            &format!("HOST_UID={uid}"),
            "--build-arg",
            &format!("HOST_GID={host_gid}"),
            "--build-arg",
            &format!(
                "IMAGE_USER={}",
                if image_user.is_empty() {
                    "root"
                } else {
                    image_user
                }
            ),
            "-",
        ])
        .stdin(Stdio::piped())
        .spawn()
        .context("building UID-adjusted devcontainer image")?;
    let written = child
        .stdin
        .take()
        .unwrap()
        .write_all(include_bytes!("devcontainer-uid.Dockerfile"));
    let status = child.wait()?;
    if !status.success() {
        bail!("building UID-adjusted devcontainer image exited with {status}");
    }
    written?;
    Ok(())
}

/// The hash a container is labelled with: of what `docker build` and
/// `docker run` are given and the `postCreateCommand`s, not of the file's
/// text (#1110), so a comment or a reformat is no change. UID mapping also depends
/// on the host IDs and the selected account.
fn config_hash(dc: &DevContainer, root: &Path, id: &str) -> String {
    // `containerEnv` and `build.args` keep the file's key order, which
    // means nothing to the container.
    let mut dc = dc.clone();
    dc.env.sort();
    if let Source::Build { args, .. } = &mut dc.source {
        args.sort();
    }
    let mut parts = run_args(&dc, root, id, "");
    if let Some((uid, gid)) = host_ids(&dc) {
        parts.push(format!("updateRemoteUserUID={uid}:{gid}"));
        parts.push(dc.remote_user.clone().unwrap_or_default());
    }
    parts.extend(build_args(&dc, root, id, PullPolicy::Missing, None).unwrap_or_default());
    for argv in &dc.post_create {
        parts.push(String::from("postCreateCommand"));
        parts.extend(argv.iter().cloned());
    }
    hash(&parts.join("\0"))
}

/// Whether `docker top` output lists a croft running in the container: a
/// session attached from another terminal, which removing the container
/// would kill with its unsaved edits (#1110).
fn croft_attached(top: &str) -> bool {
    top.lines()
        .skip(1)
        .any(|l| l.split_whitespace().any(|w| w == CONTAINER_BINARY))
}

/// `docker exec` arguments running `argv` in the container.
pub fn exec_args(dc: &DevContainer, container: &str, argv: &[String], tty: bool) -> Vec<String> {
    let mut out = vec!["exec".to_string()];
    if tty {
        out.push("-it".into());
        for var in ["TERM", "COLORTERM"] {
            if std::env::var_os(var).is_some() {
                out.push("-e".into());
                out.push(var.into());
            }
        }
        // The croft inside draws into this terminal but cannot see the
        // variables that name it (#2661).
        let underline =
            crate::color_depth::underline_colors_supported(|name| std::env::var(name).ok());
        out.push("-e".into());
        out.push(format!(
            "{}={}",
            crate::color_depth::UNDERLINE_COLORS_ENV,
            if underline { "1" } else { "0" }
        ));
    }
    if let Some(user) = &dc.remote_user {
        out.push("-u".into());
        out.push(user.clone());
    }
    out.push("-w".into());
    out.push(dc.workspace_folder.clone());
    out.push(container.into());
    out.extend(argv.iter().cloned());
    out
}

fn docker(args: &[String]) -> Result<std::process::ExitStatus> {
    Command::new("docker")
        .args(args)
        .status()
        .context("running docker (is it installed and on PATH?)")
}

fn docker_out(args: &[&str]) -> Result<String> {
    let out = Command::new("docker")
        .args(args)
        .stderr(Stdio::inherit())
        .output()
        .context("running docker (is it installed and on PATH?)")?;
    if !out.status.success() {
        bail!("docker {} exited with {}", args.join(" "), out.status);
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn step(msg: &str) {
    eprintln!("devcontainer: {msg}");
}

/// The binary to install into a container of architecture `arch`:
/// `$CROFT_DEVCONTAINER_BINARY`, else a static cross-build (as `croft <host>`
/// ships), else this executable.
fn binary_for(arch: &str) -> Result<PathBuf> {
    if let Some(p) = std::env::var_os("CROFT_DEVCONTAINER_BINARY") {
        return Ok(PathBuf::from(p));
    }
    if let Some(triple) = crate::remote::arch_to_musl_triple(arch) {
        match crate::remote::cross_build_unavailable(triple) {
            None => {
                let (tx, rx) = std::sync::mpsc::channel::<String>();
                let printer = std::thread::spawn(move || {
                    for line in rx {
                        eprintln!("  {line}");
                    }
                });
                let built = crate::remote::cross_build_static(triple, &tx);
                drop(tx);
                let _ = printer.join();
                return built;
            }
            Some(reason) => step(&format!(
                "static build unavailable ({reason}); installing this croft binary instead"
            )),
        }
    }
    std::env::current_exe().context("locating the croft executable")
}

fn initialize_workspace(root: &Path, commands: &[Vec<String>]) -> Result<()> {
    std::thread::scope(|scope| {
        let jobs: Vec<_> = commands
            .iter()
            .map(|argv| {
                scope.spawn(|| -> Result<()> {
                    let status = crate::proc::command(&argv[0])
                        .args(&argv[1..])
                        .current_dir(root)
                        .status()
                        .with_context(|| format!("running initializeCommand {}", argv[0]))?;
                    if !status.success() {
                        bail!("initializeCommand {} exited with {status}", argv[0]);
                    }
                    Ok(())
                })
            })
            .collect();
        for job in jobs {
            job.join().expect("initializeCommand worker panicked")?;
        }
        Ok(())
    })
}

fn run_post_attach(dc: &DevContainer, root: &Path, container: &str) -> Result<()> {
    std::thread::scope(|scope| {
        let mut jobs = Vec::new();
        for command in &dc.post_attach {
            let argv: Vec<_> = command
                .iter()
                .map(|arg| {
                    substitute(arg, root, &dc.workspace_folder, &|key| {
                        std::env::var(key).ok()
                    })
                })
                .collect();
            let args = exec_args(dc, container, &argv, false);
            jobs.push(scope.spawn(move || -> Result<()> {
                let status = docker(&args).context("running postAttachCommand")?;
                if !status.success() {
                    bail!("postAttachCommand exited with {status}");
                }
                Ok(())
            }));
        }
        for job in jobs {
            job.join().expect("postAttachCommand worker panicked")?;
        }
        Ok(())
    })
}

/// Bring up `root`'s dev container and run croft in it on this terminal.
/// `name` selects a config (`list_configs`). Leaving it off uses the only
/// config, or lists them.
pub fn up_and_attach(root: &Path, name: Option<&str>, rebuild: bool) -> Result<()> {
    let root = root
        .canonicalize()
        .with_context(|| format!("opening {}", root.display()))?;
    let config = resolve_config(&root, name)?;
    let id = config.id.clone();
    let text = std::fs::read_to_string(&config.path)
        .with_context(|| format!("reading {}", config.path.display()))?;
    let mut dc = parse(&text, &config.path, &root, &|k| std::env::var(k).ok())?;
    initialize_workspace(&root, &dc.initialize)?;
    let config_hash = config_hash(&dc, &root, &id);

    let label = format!("label={WORKSPACE_LABEL}={}", root.display());
    let id_label = format!("label={ID_LABEL}={id}");
    let mut container = docker_out(&["ps", "-aq", "--filter", &label, "--filter", &id_label])?
        .lines()
        .next()
        .map(str::to_string);
    // A container made before configs were named carries only the workspace
    // label. Reuse it for the flat file that owned the workspace then, not
    // for `.devcontainer/<name>/` (including a folder named `default`).
    if container.is_none()
        && reuses_unlabelled_container(&root, &config)
        && let Ok(ids) = docker_out(&["ps", "-aq", "--filter", &label])
    {
        for cid in ids.lines().filter(|l| !l.is_empty()) {
            // Fail closed: an inspect error is not evidence the container
            // has no config id. Only a successful read of an absent label
            // means this is the pre-naming container.
            let got = docker_out(&[
                "inspect",
                "-f",
                &format!("{{{{index .Config.Labels \"{ID_LABEL}\"}}}}"),
                cid,
            ])?;
            if got.is_empty() || got == "<no value>" {
                container = Some(cid.to_string());
                break;
            }
        }
    }
    if let Some(id) = container.clone() {
        if rebuild {
            // Fail closed: a check that can't be made is no evidence that
            // nothing would be lost.
            let unsure = "can't tell whether croft is running in the container, so --rebuild \
                          leaves it in place";
            let running = docker_out(&["inspect", "-f", "{{.State.Running}}", &id])
                .context(unsure)?
                == "true";
            if running && croft_attached(&docker_out(&["top", &id]).context(unsure)?) {
                bail!(
                    "croft is still running in this container, in another terminal; quit it \
                     there first so its unsaved edits are not lost, or remove the container \
                     yourself with `docker rm -f {}`",
                    &id[..id.len().min(12)]
                );
            }
            step("replacing the container (--rebuild)");
            docker_out(&["rm", "-f", &id])?;
            container = None;
        } else {
            let made_from = docker_out(&[
                "inspect",
                "-f",
                &format!("{{{{index .Config.Labels \"{CONFIG_LABEL}\"}}}}"),
                &id,
            ])
            .unwrap_or_default();
            // A croft before #1110 labelled the hash of the file's text.
            if made_from != config_hash && made_from != hash(&text) {
                step(
                    "devcontainer.json changed since this container was created; run \
                     `croft devcontainer --rebuild` to recreate it (this discards changes \
                     made inside the container)",
                );
                // Until it is rebuilt, the workspace sits where the container
                // was made to mount it, not where the edited config says.
                let made_in = docker_out(&["inspect", "-f", "{{.Config.WorkingDir}}", &id])?;
                if !made_in.is_empty() {
                    dc.workspace_folder = made_in;
                }
            }
        }
    }

    let container = match container {
        Some(id) => {
            if docker_out(&["inspect", "-f", "{{.State.Running}}", &id])? != "true" {
                step("starting the container");
                docker_out(&["start", &id])?;
            }
            id
        }
        None => {
            prepare_image(&mut dc, &root, &id, &config_hash)?;
            step("creating the container");
            let args = run_args(&dc, &root, &id, &config_hash);
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let id = docker_out(&refs)?;
            for argv in &dc.post_create {
                step(&format!("postCreateCommand: {}", argv.join(" ")));
                let ok = docker(&exec_args(&dc, &id, argv, false));
                if !matches!(&ok, Ok(status) if status.success()) {
                    // A half-set-up container carries the current config hash,
                    // so the next run would reuse it and skip setup: remove it.
                    let _ = docker_out(&["rm", "-f", &id]);
                    let status = ok?;
                    bail!("postCreateCommand exited with {status}");
                }
            }
            id
        }
    };

    let arch = docker_out(&["exec", &container, "uname", "-m"])?;
    let binary = binary_for(&arch)?;
    step(&format!("installing {}", binary.display()));
    docker_out(&[
        "cp",
        &binary.display().to_string(),
        &format!("{container}:{CONTAINER_BINARY}"),
    ])?;
    let probe = exec_args(
        &dc,
        &container,
        &[CONTAINER_BINARY.into(), "--version".into()],
        false,
    );
    let refs: Vec<&str> = probe.iter().map(String::as_str).collect();
    if docker_out(&refs).is_err() {
        bail!(
            "the installed croft does not run in this image (likely a libc mismatch); \
             run `croft setup-cross` for a static build, or point CROFT_DEVCONTAINER_BINARY at one"
        );
    }

    let dismissed = config::push(&root, &dc, &container);
    run_post_attach(&dc, &root, &container)?;

    let mut args = exec_args(
        &dc,
        &container,
        &[CONTAINER_BINARY.into(), dc.workspace_folder.clone()],
        true,
    );
    if dismissed {
        // Only this TTY inherits the user's choice. Do not add a
        // user-only preference to the shared config projection.
        args.splice(2..2, ["-e".into(), format!("{}=1", config::DISMISS_ENV)]);
    }
    let status = docker(&args)?;
    step(&format!(
        "left the container running; `docker rm -f {}` removes it",
        &container[..container.len().min(12)]
    ));
    if !status.success() {
        bail!("croft in the container exited with {status}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_str(text: &str) -> DevContainer {
        let root = Path::new("/home/me/proj");
        parse(
            text,
            &root.join(".devcontainer/devcontainer.json"),
            root,
            &|k| (k == "USER").then(|| "me".to_string()),
        )
        .unwrap()
    }

    /// Parsing handles JSONC image and build configs, variable substitution, mount
    /// CSV-quoting, lifecycle commands, and rejects configs with neither image nor build.
    #[test]
    fn parse_handles_image_build_mounts_variables_and_errors() {
        assert_eq!(mount_field("source", "/w/app"), "source=/w/app");
        assert_eq!(mount_field("source", "/w/a,b"), "\"source=/w/a,b\"");
        assert_eq!(mount_field("source", "/w/a\"b"), "\"source=/w/a\"\"b\"");

        assert_eq!(
            substitute(
                "${nope}/${localWorkspaceFolderBasename}",
                Path::new("/a/b"),
                "",
                &|_| None,
            ),
            "${nope}/b"
        );
        assert_eq!(
            substitute("${localEnv:MISSING:dflt}", Path::new("/"), "", &|_| None),
            "dflt"
        );

        let dc = parse_str(
            r#"{
              // the image
              "image": "mcr.microsoft.com/devcontainers/rust:1", /* pinned */
              "forwardPorts": [3000, "8080", "db:5432"],
              "postCreateCommand": "cargo fetch",
              "containerEnv": { "WHO": "${localEnv:USER}" },
              "remoteUser": "vscode",
            }"#,
        );
        assert_eq!(
            dc.source,
            Source::Image("mcr.microsoft.com/devcontainers/rust:1".into())
        );
        assert_eq!(dc.ports, ["127.0.0.1:3000:3000", "127.0.0.1:8080:8080"]);
        assert_eq!(dc.post_create.len(), 1);
        assert_eq!(dc.post_create[0], ["sh", "-c", "cargo fetch"]);
        assert_eq!(dc.env, [(String::from("WHO"), String::from("me"))]);
        assert_eq!(dc.workspace_folder, "/workspaces/proj");
        assert_eq!(
            dc.workspace_mount,
            "type=bind,source=/home/me/proj,target=/workspaces/proj"
        );
        assert_eq!(dc.remote_user.as_deref(), Some("vscode"));

        let built = parse_str(
            r#"{
              "build": { "dockerfile": "Dockerfile", "context": "..", "args": { "V": "1" } },
              "mounts": [
                "source=${localWorkspaceFolder}/.cache,target=/cache,type=bind",
                { "source": "vol", "target": "${containerWorkspaceFolder}/target", "type": "volume" }
              ],
              "postCreateCommand": { "a": ["make", "deps"], "b": "echo hi" }
            }"#,
        );
        assert_eq!(
            built.source,
            Source::Build {
                dockerfile: PathBuf::from("/home/me/proj/.devcontainer/Dockerfile"),
                context: PathBuf::from("/home/me/proj/.devcontainer/.."),
                args: vec![("V".into(), "1".into())],
            }
        );
        assert_eq!(
            built.mounts,
            [
                "source=/home/me/proj/.cache,target=/cache,type=bind",
                "type=volume,source=vol,target=/workspaces/proj/target",
            ]
        );
        assert_eq!(built.post_create.len(), 2);
        assert_eq!(built.post_create[0], ["make", "deps"]);

        let root = Path::new("/p");
        assert!(parse("{}", &root.join(".devcontainer.json"), root, &|_| None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn host_initializers_expand_variables_run_in_workspace_and_report_failure() {
        let dir = tempfile::tempdir().unwrap();
        let dc = parse_str(
            r#"{
            "image": "local:dev",
            "initializeCommand": {
                "prepare": "echo ready > marker",
                "check": ["sh", "-c", "echo \"$1\" > argument", "sh", "${localWorkspaceFolder}/two words"]
            }
        }"#,
        );
        initialize_workspace(dir.path(), &dc.initialize).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.path().join("marker")).unwrap(),
            "ready\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("argument")).unwrap(),
            "/home/me/proj/two words\n"
        );
        let dc = parse_str(r#"{"image":"local:dev","initializeCommand":"exit 3"}"#);
        assert!(initialize_workspace(dir.path(), &dc.initialize).is_err());
    }

    /// Docker build/run/exec arguments encode labels, mounts, ports, per-config image
    /// tags, container vs remote users, and terminal underline-colour capability (#2661).
    #[test]
    fn docker_args_encode_config_users_tags_and_underline_env() {
        let root = Path::new("/home/me/proj");
        let dc = parse_str(
            r#"{ "build": { "dockerfile": "Dockerfile" }, "forwardPorts": [3000],
                 "mounts": ["type=volume,target=/x"], "runArgs": ["--cap-add=SYS_PTRACE"] }"#,
        );
        let build = build_args(&dc, root, "default", PullPolicy::Missing, None).unwrap();
        let tag = image_tag(root, "default");
        assert_eq!(build[..3], ["build", "-t", tag.as_str()]);
        assert_eq!(build.last().unwrap(), "/home/me/proj/.devcontainer/.");

        let run = run_args(&dc, root, "default", "abc");
        let joined = run.join(" ");
        assert!(joined.contains("--label croft.devcontainer=/home/me/proj"));
        assert!(joined.contains("--label croft.devcontainer.id=default"));
        assert!(joined.contains("--label croft.devcontainer.config=abc"));
        assert!(joined.contains("-p 127.0.0.1:3000:3000"));
        assert!(joined.contains("--mount type=volume,target=/x"));
        assert!(joined.contains("--cap-add=SYS_PTRACE"));
        assert!(
            joined.contains(&format!("--entrypoint sh {tag} -c")),
            "{joined}"
        );

        assert_ne!(image_tag(root, "native"), image_tag(root, "cross"));
        let native = run_args(&dc, root, "native", "abc").join(" ");
        let cross = run_args(&dc, root, "cross", "abc").join(" ");
        assert!(native.contains("--label croft.devcontainer.id=native"));
        assert!(cross.contains("--label croft.devcontainer.id=cross"));
        assert_ne!(native, cross);

        let exec = exec_args(&dc, "c1", &["ls".into()], false);
        assert_eq!(exec, ["exec", "-w", "/workspaces/proj", "c1", "ls"]);
        let tty = exec_args(&dc, "c1", &["croft".into()], true).join(" ");
        let told = if crate::color_depth::underline_colors_supported(|n| std::env::var(n).ok()) {
            "-e CROFT_UNDERLINE_COLORS=1"
        } else {
            "-e CROFT_UNDERLINE_COLORS=0"
        };
        assert!(tty.contains(told), "{tty}");

        let container_only = parse_str(r#"{ "image": "x", "containerUser": "${localEnv:USER}" }"#);
        assert_eq!(container_only.container_user.as_deref(), Some("me"));
        assert_eq!(container_only.remote_user, None);
        let run = run_args(&container_only, Path::new("/w"), "id", "h");
        let at = run.iter().position(|a| a == "-u").expect("run -u");
        assert_eq!(run[at + 1], "me");
        assert!(
            !exec_args(&container_only, "c", &["sh".to_string()], false)
                .contains(&"-u".to_string())
        );

        let both_users = parse_str(r#"{ "image": "x", "containerUser": "a", "remoteUser": "b" }"#);
        let exec = exec_args(&both_users, "c", &["sh".to_string()], false);
        assert_eq!(exec[exec.iter().position(|a| a == "-u").unwrap() + 1], "b");
    }

    /// #1110: the container config hash ignores comments, formatting, and map key
    /// order while catching semantic changes, and `croft_attached` detects live
    /// container sessions in `docker top`.
    #[test]
    fn config_hash_and_attached_croft_detection() {
        let root = Path::new("/home/me/proj");
        let of = |text: &str| config_hash(&parse_str(text), root, "default");
        let base = of(r#"{ "image": "ubuntu:24.04", "postCreateCommand": "make" }"#);
        for same in [
            "// Set up.\n{\n  \"image\": \"ubuntu:24.04\",\n  \"postCreateCommand\": \"make\", // why\n}\n",
            r#"{ "postCreateCommand": "make", "image": "ubuntu:24.04" }"#,
            r#"{ "image": "ubuntu:24.04", "postCreateCommand": "make", "updateRemoteUserUID": true }"#,
        ] {
            assert_eq!(of(same), base, "{same}");
        }
        let env = of(r#"{ "image": "u", "containerEnv": { "A": "1", "B": "2" } }"#);
        assert_eq!(
            of(r#"{ "image": "u", "containerEnv": { "B": "2", "A": "1" } }"#),
            env,
            "key order"
        );
        assert_ne!(
            of(r#"{ "image": "u", "containerEnv": { "A": "1", "B": "3" } }"#),
            env
        );
        let build = |args: &str| {
            of(&format!(
                r#"{{ "build": {{ "dockerfile": "Dockerfile", "args": {args} }} }}"#
            ))
        };
        assert_eq!(
            build(r#"{ "X": "1", "Y": "2" }"#),
            build(r#"{ "Y": "2", "X": "1" }"#)
        );
        for changed in [
            r#"{ "image": "ubuntu:26.04", "postCreateCommand": "make" }"#,
            r#"{ "image": "ubuntu:24.04", "postCreateCommand": "make test" }"#,
            r#"{ "image": "ubuntu:24.04", "postCreateCommand": "make", "forwardPorts": [8000] }"#,
        ] {
            assert_ne!(of(changed), base, "{changed}");
        }
        assert_ne!(
            of(r#"{ "image": "x", "containerUser": "a", "remoteUser": "b" }"#),
            of(r#"{ "image": "x", "containerUser": "z", "remoteUser": "b" }"#),
            "changed containerUser needs a new container"
        );

        let top = |cmd: &str| {
            format!("UID PID PPID C STIME TTY TIME CMD\nroot 1 0 0 10:00 ? 00:00:00 {cmd}\n")
        };
        assert!(croft_attached(&top(
            "/usr/local/bin/croft /workspaces/proj"
        )));
        assert!(!croft_attached(&top(
            "sh -c trap 'exit 0' TERM; while :; do sleep 3600 & wait $!; done"
        )));
        assert!(!croft_attached(&top("/home/me/bin/croft-helper")));
        assert!(!croft_attached(""));
    }

    /// `uid_image_options` consumes only `--pull`, extracts the last `--platform`,
    /// `--user`/`-u`, and `--disable-content-trust` (merged with `DOCKER_CONTENT_TRUST`),
    /// preserves other `runArgs`, and rejects malformed option values.
    #[test]
    fn uid_image_options_parses_pull_platform_user_and_trust() {
        use PullPolicy::{Always, Missing, Never};
        struct PullOpt<'a>(&'a [&'a str], PullPolicy, &'a [&'a str]);
        struct StrOpt<'a>(&'a [&'a str], Option<&'a str>);
        struct TrustOpt<'a>(&'a str, &'a [&'a str], bool);

        for PullOpt(input, policy, remaining) in [
            PullOpt(&[], Missing, &[]),
            PullOpt(&["--read-only", "--pull=always"], Always, &["--read-only"]),
            PullOpt(&["--pull", "missing"], Missing, &[]),
            PullOpt(&["--pull=always", "--pull", "never"], Never, &[]),
            PullOpt(
                &["--label", "--pull=always", "-it", "--pull", "always"],
                Always,
                &["--label", "--pull=always", "-it"],
            ),
            PullOpt(
                &["-itl", "--pull=always", "-lkey=value", "--pull=never"],
                Never,
                &["-itl", "--pull=always", "-lkey=value"],
            ),
            PullOpt(&["--", "--pull=always"], Missing, &["--", "--pull=always"]),
            PullOpt(
                &["image", "--pull=always"],
                Missing,
                &["image", "--pull=always"],
            ),
        ] {
            let args: Vec<_> = input.iter().map(|s| s.to_string()).collect();
            let opts = uid_image_options(&args, "").unwrap();
            assert_eq!(opts.pull, policy, "{input:?}");
            assert_eq!(opts.platform, None, "{input:?}");
            assert_eq!(opts.run_args.as_slice(), remaining, "{input:?}");
        }

        for StrOpt(input, expected) in [
            StrOpt(&["--platform", "linux/arm64"], Some("linux/arm64")),
            StrOpt(
                &["--platform=linux/amd64", "--platform=linux/arm/v7"],
                Some("linux/arm/v7"),
            ),
            StrOpt(&["--label", "--platform=linux/arm64"], None),
            StrOpt(&["--", "--platform", "linux/arm64"], None),
        ] {
            let args: Vec<_> = input.iter().map(|s| s.to_string()).collect();
            let opts = uid_image_options(&args, "").unwrap();
            assert_eq!(opts.platform.as_deref(), expected, "{input:?}");
            assert_eq!(opts.run_args.as_slice(), input, "{input:?}");
        }

        for StrOpt(input, expected) in [
            StrOpt(&["--user", "1000:staff"], Some("1000:staff")),
            StrOpt(&["-u", "staff", "--user=1000"], Some("1000")),
            StrOpt(&["-u1000", "-itu=3000"], Some("3000")),
            StrOpt(&["-itu", "1234"], Some("1234")),
            StrOpt(&["-u=dev:42"], Some("dev:42")),
            StrOpt(
                &["--label", "--user=1000", "-eFOO=bar", "--", "-u1000"],
                None,
            ),
        ] {
            let args: Vec<_> = input.iter().map(|s| s.to_string()).collect();
            let opts = uid_image_options(&args, "").unwrap();
            assert_eq!(opts.user.as_deref(), expected, "{input:?}");
            assert_eq!(opts.run_args.as_slice(), input, "{input:?}");
        }

        for TrustOpt(env, flags, expected) in [
            TrustOpt("", &[], false),
            TrustOpt("0", &[], false),
            TrustOpt("False", &[], false),
            TrustOpt("1", &[], true),
            TrustOpt("arbitrary", &[], true),
            TrustOpt("", &["--disable-content-trust=0"], true),
            TrustOpt("1", &["--disable-content-trust"], false),
            TrustOpt(
                "1",
                &["--disable-content-trust=false", "--disable-content-trust=T"],
                false,
            ),
            TrustOpt(
                "",
                &[
                    "--disable-content-trust=true",
                    "--disable-content-trust=False",
                ],
                true,
            ),
            TrustOpt("", &["--label", "--disable-content-trust=false"], false),
        ] {
            let args: Vec<_> = flags.iter().map(|s| s.to_string()).collect();
            let opts = uid_image_options(&args, env).unwrap();
            assert_eq!(opts.content_trust, expected, "{env:?} {flags:?}");
            assert_eq!(opts.run_args.as_slice(), flags, "{env:?} {flags:?}");
        }

        for bad in ["--pull", "--pull=", "--pull=sometimes", "--platform"] {
            assert!(uid_image_options(&[bad.into()], "").is_err(), "{bad}");
        }
    }

    /// `inspect_base_user` and `build_args` honour `PullPolicy` and `--platform` for
    /// both `Source::Image` bases and locally built `Source::Build` tags.
    #[test]
    fn inspect_base_user_enforces_pull_policy_and_platform() {
        use PullPolicy::{Always, Missing, Never};
        struct PullCase<'a>(
            PullPolicy,
            bool,
            bool,
            &'a [&'a str],
            Result<&'a str, &'a str>,
        );
        let base = Source::Image("base:test".into());
        for PullCase(policy, cached, pull_fails, expected_calls, expected_user) in [
            PullCase(Always, true, false, &["pull", "inspect"], Ok("fresh")),
            PullCase(Always, true, true, &["pull"], Err("pull failed")),
            PullCase(Missing, true, false, &["inspect"], Ok("cached")),
            PullCase(
                Missing,
                false,
                false,
                &["inspect", "pull", "inspect"],
                Ok("fresh"),
            ),
            PullCase(
                Missing,
                false,
                true,
                &["inspect", "pull"],
                Err("pull failed"),
            ),
            PullCase(Never, true, false, &["inspect"], Ok("cached")),
            PullCase(Never, false, false, &["inspect"], Err("image missing")),
        ] {
            let mut calls = Vec::new();
            let mut user = cached.then_some("cached");
            let result = inspect_base_user(
                &base,
                "local-tag",
                policy,
                Some("linux/arm64"),
                |args| match args {
                    ["pull", "--platform", "linux/arm64", "base:test"] => {
                        calls.push("pull");
                        if pull_fails {
                            bail!("pull failed");
                        }
                        user = Some("fresh");
                        Ok(String::new())
                    }
                    [
                        "image",
                        "inspect",
                        "-f",
                        "{{json .Config}}",
                        "--platform",
                        "linux/arm64",
                        "base:test",
                    ] => {
                        calls.push("inspect");
                        user.map(|u| serde_json::json!({"User": u}).to_string())
                            .context("image missing")
                    }
                    _ => panic!("unexpected Docker command {args:?}"),
                },
            );
            assert_eq!(calls.as_slice(), expected_calls, "{policy:?}");
            let result = result.map(|(image, user)| {
                assert_eq!(image, "base:test");
                user.expect("image without triggers")
            });
            assert_eq!(
                result.as_deref().map_err(ToString::to_string),
                expected_user.map_err(str::to_owned)
            );
        }

        let dc = parse_str(r#"{ "build": { "dockerfile": "Dockerfile" } }"#);
        let root = Path::new("/home/me/proj");
        let tag = image_tag(root, "default");
        for policy in [Always, Missing, Never] {
            let args = build_args(&dc, root, "default", policy, Some("linux/arm64")).unwrap();
            assert!(args.windows(2).any(|a| a == ["--platform", "linux/arm64"]));
            assert_eq!(args.iter().any(|a| a == "--pull"), policy == Always);
            for local_user in [Some("built-user"), None] {
                let result =
                    inspect_base_user(&dc.source, &tag, policy, Some("linux/arm64"), |args| {
                        assert_eq!(
                            args,
                            [
                                "image",
                                "inspect",
                                "-f",
                                "{{json .Config}}",
                                "--platform",
                                "linux/arm64",
                                tag.as_str()
                            ]
                        );
                        local_user
                            .map(|u| serde_json::json!({"User": u}).to_string())
                            .context("local tag missing")
                    });
                match local_user {
                    Some(user) => {
                        assert_eq!(result.unwrap(), (tag.as_str(), Some(user.to_owned())))
                    }
                    None => assert_eq!(result.unwrap_err().to_string(), "local tag missing"),
                }
            }
        }
    }

    /// Images with non-empty `OnBuild` triggers skip UID image derivation for both
    /// `Source::Image` and locally built `Source::Build` configs.
    #[test]
    fn inspect_base_user_skips_uid_derivation_on_onbuild_triggers() {
        let base = Source::Image("base:test".into());
        for (config, expected_user) in [
            (
                r#"{"User":"dev","OnBuild":["COPY requirements.txt /app/requirements.txt"]}"#,
                None,
            ),
            (r#"{"User":"dev","OnBuild":[]}"#, Some("dev")),
            (r#"{"User":"dev","OnBuild":null}"#, Some("dev")),
            (r#"{"User":"dev"}"#, Some("dev")),
            ("{}", Some("")),
        ] {
            let (image, user) = inspect_base_user(&base, "local", PullPolicy::Never, None, |_| {
                Ok(config.into())
            })
            .unwrap();
            assert_eq!(image, "base:test");
            assert_eq!(user.as_deref(), expected_user, "{config}");
        }

        let dc = parse_str(r#"{"build":{"dockerfile":"Dockerfile"},"remoteUser":"dev"}"#);
        let (image, user) = inspect_base_user(
            &dc.source,
            "local-build",
            PullPolicy::Always,
            None,
            |args| {
                assert_eq!(
                    args,
                    ["image", "inspect", "-f", "{{json .Config}}", "local-build"]
                );
                Ok(
                    r#"{"User":"root","OnBuild":["COPY requirements.txt /app/requirements.txt"]}"#
                        .into(),
                )
            },
        )
        .unwrap();
        assert_eq!((image, user), ("local-build", None));
    }

    /// `updateRemoteUserUID: false` disables host ID mapping, and any numeric GID in
    /// remote, container, or image USER pins the group across remapping.
    #[test]
    fn uid_mapping_respects_opt_out_and_pinned_gids() {
        let dc =
            parse_str(r#"{ "image": "x", "remoteUser": "dev", "updateRemoteUserUID": false }"#);
        assert!(!dc.update_remote_user_uid);
        assert_eq!(host_ids(&dc), None);

        for (remote, container, image, pinned) in [
            (Some("dev:1000"), None, "", true),
            (Some("dev"), Some("dev:0"), "", true),
            (Some("dev"), Some("dev:dev"), "dev:1000", true),
            (None, None, "dev:1000", true),
            (Some("dev:dev"), Some("dev:group2"), "dev:dev", false),
            (Some("dev:"), None, "", false),
        ] {
            assert_eq!(
                has_pinned_gid(remote, container, image),
                pinned,
                "{remote:?} {container:?} {image}"
            );
        }
    }

    #[cfg(target_os = "linux")]
    fn uid_update_test_script() -> String {
        let (_, script) = include_str!("devcontainer-uid.Dockerfile")
            .split_once("RUN <<'UPDATE_UID'\n")
            .unwrap();
        let (script, _) = script.split_once("\nUPDATE_UID\n").unwrap();
        script
            .replace("/etc/passwd", "passwd")
            .replace("/etc/group", "group")
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn symlinked_home_updates_only_matching_owners_and_groups() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("update.sh"), uid_update_test_script()).unwrap();
        let status = crate::proc::command("sh")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/devcontainer-uid-ownership.sh"
            ))
            .current_dir(dir.path())
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// The Linux UID remap script keeps pinned numeric runtime UIDs untouched without
    /// walking `$HOME`, and preserves GIDs shared with or owned by other accounts.
    #[cfg(target_os = "linux")]
    #[test]
    fn uid_script_preserves_pinned_runtime_uids_and_shared_groups() {
        use std::os::unix::fs::PermissionsExt;

        let base_script = uid_update_test_script();
        let walk_script = format!("find() {{ echo walk >> walks; }}\n{base_script}");
        let dir = tempfile::tempdir().unwrap();
        let passwd = dir.path().join("passwd");
        let group = dir.path().join("group");
        let home = dir.path().join("home/dev");
        std::fs::create_dir_all(home.join("workspace")).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
        let walks = dir.path().join("walks");

        for (container_user, image_user, expected_id) in [
            ("1000", "root", 1000),
            ("1000:staff", "root", 1000),
            ("", "1000:staff", 1000),
            ("3000", "root", 2000),
            ("dev", "root", 2000),
        ] {
            std::fs::write(&walks, "").unwrap();
            std::fs::write(
                &passwd,
                format!(
                    "dev:x:1000:1000::{}:/bin/sh\nother:x:3000:3000::/:/bin/sh\n",
                    home.display()
                ),
            )
            .unwrap();
            std::fs::write(&group, "dev:x:1000:\nother:x:3000:\n").unwrap();
            let status = crate::proc::command("sh")
                .args(["-c", &walk_script])
                .current_dir(dir.path())
                .env("ACCOUNT", "dev")
                .env("HOST_UID", "2000")
                .env("HOST_GID", "2000")
                .env("IMAGE_USER", image_user)
                .env("CONTAINER_USER", container_user)
                .status()
                .unwrap();
            assert!(status.success());
            assert_eq!(
                std::fs::read_to_string(&passwd).unwrap(),
                format!(
                    "dev:x:{expected_id}:{expected_id}::{}:/bin/sh\nother:x:3000:3000::/:/bin/sh\n",
                    home.display()
                )
            );
            assert_eq!(
                std::fs::read_to_string(&group).unwrap(),
                format!("dev:x:{expected_id}:\nother:x:3000:\n")
            );
            assert_eq!(
                std::fs::read_to_string(&walks).unwrap().is_empty(),
                expected_id == 1000
            );
        }

        // The destination GID (2000) has no entry in the group file.
        for (app_gid, members, expected_gid) in [
            (1500, "app", 1000),
            (1500, "dev,app", 1000),
            (1000, "", 1000),
            (2000, "", 1000),
            (1500, "dev", 2000),
            (1500, "", 2000),
        ] {
            let app = format!("app:x:3000:{app_gid}::/:/bin/sh\n");
            std::fs::write(&passwd, format!("dev:x:1000:1000::/:/bin/sh\n{app}")).unwrap();
            std::fs::write(&group, format!("dev:x:1000:{members}\n")).unwrap();
            let status = crate::proc::command("sh")
                .args(["-c", &base_script])
                .current_dir(dir.path())
                .env("ACCOUNT", "dev")
                .env("HOST_UID", "4000")
                .env("HOST_GID", "2000")
                .env("IMAGE_USER", "root")
                .env("CONTAINER_USER", "app")
                .status()
                .unwrap();
            assert!(status.success());
            assert_eq!(
                std::fs::read_to_string(&passwd).unwrap(),
                format!("dev:x:4000:{expected_gid}::/:/bin/sh\n{app}")
            );
            assert_eq!(
                std::fs::read_to_string(&group).unwrap(),
                format!("dev:x:{expected_gid}:{members}\n")
            );
        }
    }

    /// Config discovery lists flat and named configs stably, resolves unambiguous or
    /// selected configs with friendly titles on error, and limits unlabelled-container
    /// reuse to the primary flat config.
    #[test]
    fn config_discovery_resolution_and_unlabelled_reuse() {
        // Lone root `.devcontainer.json` owns unlabelled containers.
        let lone_root = tempfile::tempdir().unwrap();
        let root_path = lone_root.path().join(".devcontainer.json");
        std::fs::write(&root_path, r#"{ "image": "root" }"#).unwrap();
        let found = resolve_config(lone_root.path(), None).unwrap();
        assert_eq!(found.id, "single/file");
        assert!(reuses_unlabelled_container(lone_root.path(), &found));
        assert!(resolve_config(lone_root.path(), Some("single/folder")).is_err());

        // Lone `.devcontainer/devcontainer.json` uses `single/folder`.
        let lone_flat = tempfile::tempdir().unwrap();
        let flat_dir = lone_flat.path().join(".devcontainer");
        std::fs::create_dir_all(&flat_dir).unwrap();
        std::fs::write(flat_dir.join("devcontainer.json"), r#"{ "image": "u" }"#).unwrap();
        let found = resolve_config(lone_flat.path(), None).unwrap();
        assert_eq!(found.id, "single/folder");
        assert_eq!(found.path, flat_dir.join("devcontainer.json"));
        assert_eq!(
            resolve_config(lone_flat.path(), Some("single/folder"))
                .unwrap()
                .path,
            flat_dir.join("devcontainer.json")
        );

        // Multiple named configs list sorted ids and display JSON titles on error.
        let named_dir = tempfile::tempdir().unwrap();
        let nroot = named_dir.path();
        let native = nroot.join(".devcontainer/native");
        let cross = nroot.join(".devcontainer/cross");
        std::fs::create_dir_all(&native).unwrap();
        std::fs::create_dir_all(&cross).unwrap();
        std::fs::write(
            native.join("devcontainer.json"),
            r#"{ "name": "Native build", "image": "native" }"#,
        )
        .unwrap();
        std::fs::write(
            cross.join("devcontainer.json"),
            r#"{ "name": "Cross build", "image": "cross" }"#,
        )
        .unwrap();
        let ids: Vec<_> = list_configs(nroot).into_iter().map(|c| c.id).collect();
        assert_eq!(ids, ["cross", "native"]);
        assert!(
            resolve_config(nroot, None)
                .unwrap_err()
                .to_string()
                .contains("native - Native build")
        );
        assert_eq!(
            resolve_config(nroot, Some("native")).unwrap().path,
            native.join("devcontainer.json")
        );
        assert!(
            resolve_config(nroot, Some("nope"))
                .unwrap_err()
                .to_string()
                .contains("cross - Cross build")
        );

        // Flat ids stay stable alongside a named `default` folder and `.devcontainer.json`.
        let mixed = tempfile::tempdir().unwrap();
        let mroot = mixed.path();
        let flat = mroot.join(".devcontainer/devcontainer.json");
        let named = mroot.join(".devcontainer/default/devcontainer.json");
        let root_json = mroot.join(".devcontainer.json");
        std::fs::create_dir_all(named.parent().unwrap()).unwrap();
        std::fs::write(&flat, r#"{ "name": "Flat", "image": "flat" }"#).unwrap();
        std::fs::write(&named, r#"{ "name": "Named default", "image": "named" }"#).unwrap();
        std::fs::write(&root_json, r#"{ "image": "root" }"#).unwrap();
        let ids: Vec<_> = list_configs(mroot).into_iter().map(|c| c.id).collect();
        assert_eq!(ids, ["default", "single/file", "single/folder"]);
        assert_eq!(
            resolve_config(mroot, Some("single/folder")).unwrap().path,
            flat
        );
        assert_eq!(
            resolve_config(mroot, Some("single/file")).unwrap().path,
            root_json
        );
        assert_eq!(resolve_config(mroot, Some("default")).unwrap().path, named);
        let listed = resolve_config(mroot, None).unwrap_err().to_string();
        assert!(listed.contains("single/folder - Flat"), "{listed}");
        assert!(reuses_unlabelled_container(
            mroot,
            &resolve_config(mroot, Some("single/folder")).unwrap()
        ));
        assert!(!reuses_unlabelled_container(
            mroot,
            &resolve_config(mroot, Some("default")).unwrap()
        ));
        assert!(!reuses_unlabelled_container(
            mroot,
            &resolve_config(mroot, Some("single/file")).unwrap()
        ));
    }
}
