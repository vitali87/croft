//! .NET / C# (`netcoredbg`) DAP launch/attach request builders and project
//! build helpers (#2021).

use super::*;

/// Build the netcoredbg `launch` or `attach` DAP request from a resolved
/// `launch.json` configuration (`type: "coreclr"` / `"dotnet"` / `"netcoredbg"`).
pub fn netcoredbg_request(rc: &ResolvedConfig) -> Value {
    let mut args = base_arguments(rc);
    if !rc.env.is_empty() {
        let env_map: Map<String, Value> =
            rc.env.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        args.insert("env".into(), Value::Object(env_map));
    }
    match rc.request {
        RequestKind::Launch => {
            // netcoredbg uses `stopAtEntry` rather than `stopOnEntry`.
            args.remove("stopOnEntry");
            args.insert("stopAtEntry".into(), json!(rc.stop_on_entry));
            args.insert("console".into(), json!("internalConsole"));
            request_value("launch", args)
        }
        RequestKind::Attach => {
            if let Some(pid) = rc.process_id {
                args.insert("processId".into(), json!(pid));
            }
            args.remove("stopOnEntry");
            args.remove("stopAtEntry");
            request_value("attach", args)
        }
    }
}

/// A project launch uses the same background build and adapter path as
/// a named configuration. The build worker fills in the output assembly.
pub fn dotnet_project_launch(csproj: &Path) -> ResolvedConfig {
    ResolvedConfig {
        name: csproj
            .file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        kind: AdapterKind::Netcoredbg,
        type_name: "coreclr".into(),
        request: RequestKind::Launch,
        program: None,
        module: None,
        args: Vec::new(),
        env: BTreeMap::new(),
        cwd: csproj.parent().map(Path::to_path_buf),
        pre_launch_task: None,
        post_debug_task: None,
        stop_on_entry: false,
        no_debug: false,
        port: None,
        process_id: None,
        pick_process: false,
        extra: Map::new(),
        ignored_keys: Vec::new(),
        root: None,
    }
}

/// Find the nearest `*.csproj` file in `file`'s ancestor directories up to
/// `bound` (inclusive), choosing deterministically (sorted by filename) when a
/// folder holds more than one.
pub fn find_csproj_for(file: &Path, bound: &Path) -> Option<PathBuf> {
    if !file.starts_with(bound) {
        return None;
    }
    let mut dir = if file.is_dir() {
        Some(file)
    } else {
        file.parent()
    };
    while let Some(d) = dir {
        if let Ok(entries) = std::fs::read_dir(d) {
            let mut projects: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("csproj"))
                })
                .collect();
            projects.sort();
            if let Some(first) = projects.into_iter().next() {
                return Some(first);
            }
        }
        if d == bound || !d.starts_with(bound) {
            break;
        }
        dir = d.parent();
    }
    None
}

/// Match the requested project in MSBuild's output. A dependency's DLL
/// can occur before or after it, and the AssemblyName may differ.
fn parse_dotnet_build_output(stdout: &str, project: &Path) -> Option<PathBuf> {
    let target = project.file_stem()?.to_str()?;
    stdout.lines().find_map(|line| {
        let (name, rhs) = line.split_once(" -> ")?;
        let path = rhs.trim();
        (name.trim() == target && path.ends_with(".dll")).then(|| PathBuf::from(path))
    })
}

/// Build `csproj` in Debug configuration with `dotnet build` and return the
/// compiled assembly `.dll` path for `netcoredbg` to launch (#2021).
pub fn build_dotnet_program(csproj: &Path) -> Result<PathBuf, String> {
    let dotnet = crate::proc::find::dotnet().ok_or_else(|| {
        String::from("dotnet SDK not found on PATH — install .NET from https://dot.net")
    })?;
    let project_dir = csproj.parent().unwrap_or_else(|| Path::new("."));
    let output = crate::proc::command_at("dotnet", &dotnet)
        .args(["build", "-c", "Debug", "--nologo"])
        .arg(csproj)
        .current_dir(project_dir)
        .output()
        .map_err(|e| format!("failed to run dotnet build: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        let detail = stderr
            .lines()
            .chain(stdout.lines())
            .find(|l| l.contains("error "))
            .or_else(|| stderr.lines().find(|l| !l.trim().is_empty()))
            .or_else(|| stdout.lines().rev().find(|l| !l.trim().is_empty()))
            .unwrap_or("dotnet build failed");
        return Err(detail.trim().to_string());
    }
    if let Some(dll) = parse_dotnet_build_output(&stdout, csproj)
        && dll.is_file()
    {
        return Ok(dll);
    }
    // Fallback: look for `<stem>.dll` under `bin/Debug/<tfm>/`.
    Err(format!(
        "dotnet build succeeded, but could not locate the output assembly for {}",
        csproj.display()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_target_dll_from_dotnet_build_stdout() {
        let stdout = "\
  Determining projects to restore...
  All projects are up-to-date for restore.
  MyLib -> /work/MyLib/bin/Debug/net8.0/MyLib.dll
  MyApp -> /work/MyApp/bin/Debug/net8.0/MyApp.dll

Build succeeded.
";
        assert_eq!(
            parse_dotnet_build_output(stdout, Path::new("MyApp.csproj")),
            Some(PathBuf::from("/work/MyApp/bin/Debug/net8.0/MyApp.dll"))
        );
        assert_eq!(
            parse_dotnet_build_output(stdout, Path::new("Other.csproj")),
            None
        );
        assert_eq!(
            parse_dotnet_build_output("App -> /tmp/Renamed.dll", Path::new("App.csproj")),
            Some(PathBuf::from("/tmp/Renamed.dll"))
        );
    }

    #[test]
    fn finds_nearest_csproj_bounded_by_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let app = tmp.path().join("src").join("App");
        let sub = app.join("Models");
        std::fs::create_dir_all(&sub).unwrap();
        let csproj = app.join("App.csproj");
        let cs = sub.join("User.cs");
        std::fs::write(&csproj, "<Project Sdk=\"Microsoft.NET.Sdk\"/>").unwrap();
        std::fs::write(&cs, "class User {}").unwrap();
        assert_eq!(find_csproj_for(&cs, tmp.path()), Some(csproj.clone()));
        assert_eq!(find_csproj_for(&cs, &tmp.path().join("other")), None);
        let config = dotnet_project_launch(&csproj);
        assert_eq!(config.cwd.as_deref(), Some(app.as_path()));
        assert_eq!(config.kind, AdapterKind::Netcoredbg);
        assert!(config.program.is_none());

        let loose = tmp.path().join("Loose.cs");
        std::fs::write(&loose, "Console.WriteLine();").unwrap();
        assert_eq!(find_csproj_for(&loose, tmp.path()), None);
    }

    #[test]
    fn netcoredbg_launch_and_attach_requests_format_properly() {
        let rc = ResolvedConfig {
            name: "Launch .NET".into(),
            kind: AdapterKind::Netcoredbg,
            type_name: "coreclr".into(),
            request: RequestKind::Launch,
            program: Some("/app/bin/Debug/net8.0/App.dll".into()),
            module: None,
            args: vec!["--port".into(), "8080".into()],
            env: BTreeMap::from([(String::from("ASPNETCORE_ENVIRONMENT"), String::from("Dev"))]),
            cwd: Some(PathBuf::from("/app")),
            pre_launch_task: None,
            post_debug_task: None,
            stop_on_entry: true,
            no_debug: false,
            port: None,
            process_id: None,
            pick_process: false,
            extra: Map::new(),
            ignored_keys: Vec::new(),
            root: None,
        };
        let req = netcoredbg_request(&rc);
        assert_eq!(req["command"], "launch");
        assert_eq!(req["arguments"]["program"], "/app/bin/Debug/net8.0/App.dll");
        assert_eq!(req["arguments"]["stopAtEntry"], true);
        assert!(req["arguments"].get("stopOnEntry").is_none());
        assert_eq!(req["arguments"]["console"], "internalConsole");
        assert_eq!(req["arguments"]["env"]["ASPNETCORE_ENVIRONMENT"], "Dev");

        let attach_rc = ResolvedConfig {
            request: RequestKind::Attach,
            program: None,
            process_id: Some(4242),
            ..rc
        };
        let attach = netcoredbg_request(&attach_rc);
        assert_eq!(attach["command"], "attach");
        assert_eq!(attach["arguments"]["processId"], 4242);
        assert!(attach["arguments"].get("stopAtEntry").is_none());
    }
}
