//! A single chart destination per invocation. Piped data in an integrated
//! terminal belongs in the host's split, outside it TGK owns the terminal.
use super::{PlotArgs, options};
use crate::plot::LiveColumns;
use crate::view_ipc::{self, MAX_CHART_BYTES};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::collections::VecDeque;
use std::io::{self, BufRead, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Stdio};

pub(super) fn render(args: &PlotArgs) -> Result<()> {
    let mut input = io::stdin().lock();
    let mut out = None;
    if args.live {
        let mut window = Window::default();
        let mut candidate: Option<String> = None;
        loop {
            let mut line = String::new();
            let limit = if args.kind == "echarts" {
                MAX_CHART_BYTES
            } else {
                64 * 1024
            };
            let read = input.by_ref().take(limit as u64 + 2).read_line(&mut line)?;
            if read == 0 {
                if let Some(first) = candidate {
                    emit(args, &mut out, window.push(args, &first)?)?;
                }
                break;
            }
            ensure!(
                line.trim_end_matches('\n').len() <= limit,
                "Live plot row exceeds {limit} bytes"
            );
            let row = line.trim_end_matches(['\r', '\n']);
            if row.trim().is_empty() || row.trim_start().starts_with('#') {
                continue;
            }
            let option = if args.kind == "echarts" {
                options::build(args, row)?
            } else {
                if let Some(first) = candidate.take() {
                    if !window
                        .columns
                        .take_header(&first, row, args.x.as_deref(), &args.y)
                    {
                        emit(args, &mut out, window.push(args, &first)?)?;
                    }
                } else if window.rows.is_empty() && LiveColumns::needs_lookahead(row) {
                    candidate = Some(row.to_owned());
                    continue;
                }
                window.push(args, row)?
            };
            emit(args, &mut out, option)?;
        }
    } else {
        let mut data = String::new();
        input
            .take(MAX_CHART_BYTES as u64 + 1)
            .read_to_string(&mut data)?;
        ensure!(
            data.len() <= MAX_CHART_BYTES,
            "Interactive plot input exceeds 8 MiB"
        );
        emit(args, &mut out, options::build(args, &data)?)?;
    }
    out.context("No data to plot")?.finish()
}

#[derive(Default)]
struct Window {
    columns: LiveColumns,
    rows: VecDeque<String>,
    bytes: usize,
}

impl Window {
    fn push(&mut self, args: &PlotArgs, row: &str) -> Result<Value> {
        if self.rows.len() == usize::from(args.window)
            && let Some(old) = self.rows.pop_front()
        {
            self.bytes -= old.len();
        }
        self.bytes += row.len() + 1;
        ensure!(
            self.bytes <= MAX_CHART_BYTES,
            "Live plot window exceeds 8 MiB. Choose a smaller --window"
        );
        self.rows.push_back(format!("{row}\n"));
        let mut data = String::with_capacity(self.bytes);
        for item in &self.rows {
            data.push_str(item);
        }
        let data = self
            .columns
            .parse(&data, args.x.as_deref(), &args.y, 1_000_000)
            .map_err(anyhow::Error::msg)?;
        options::from_data(args, data)
    }
}

enum Output {
    Print(io::Stdout),
    Split(UnixStream),
    Terminal(External),
}

fn emit(args: &PlotArgs, out: &mut Option<Output>, mut option: Value) -> Result<()> {
    if matches!(out, Some(Output::Terminal(_))) {
        // Retain the user's current zoom when merging new rows.
        option.as_object_mut().unwrap().remove("dataZoom");
    }
    let mut bytes = serde_json::to_vec(&option)?;
    ensure!(
        bytes.len() <= MAX_CHART_BYTES,
        "ECharts option exceeds 8 MiB"
    );
    if out.is_none() {
        *out = Some(if args.print_option {
            Output::Print(io::stdout())
        } else if let Some(socket) = std::env::var_os(view_ipc::SOCK_ENV) {
            Output::Split(
                view_ipc::connect_plot(socket.as_ref()).context("Cannot open chart in Croft")?,
            )
        } else {
            *out = Some(Output::Terminal(External::launch(&bytes, args.live)?));
            return Ok(());
        });
    }
    bytes.push(b'\n');
    let writer: &mut dyn Write = match out.as_mut().unwrap() {
        Output::Print(w) => w,
        Output::Split(w) => w,
        Output::Terminal(ext) => ext.child.stdin.as_mut().context("TGK chart closed")?,
    };
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}

impl Output {
    fn finish(self) -> Result<()> {
        if let Self::Terminal(mut tg) = self {
            drop(tg.child.stdin.take());
            ensure!(
                tg.child.wait()?.success(),
                "TGK chart exited unsuccessfully"
            );
        }
        Ok(())
    }
}

struct External {
    child: Child,
    path: PathBuf,
}

impl External {
    fn launch(option: &[u8], live: bool) -> Result<Self> {
        // --live needs stdin for updates. Keep the initial JSON owner-only.
        let path = view_ipc::stage_stdin(&crate::paths::croft_cache_dir(), option, Some("json"))?;
        let tg = std::env::var_os("CROFT_TG").unwrap_or_else(|| crate::proc::program("tg"));
        let mut cmd = crate::proc::command_at("tg", tg);
        cmd.args(["chart", "--interactive"]);
        if live {
            cmd.arg("--live").stdin(Stdio::piped());
        }
        cmd.arg(&path);
        match crate::proc::spawn_retrying_busy(&mut cmd) {
            Ok(child) => Ok(Self { child, path }),
            Err(e) => {
                let _ = std::fs::remove_file(path);
                Err(e)
                    .context("Cannot start tg chart. Install TGK or set CROFT_TG to its executable")
            }
        }
    }
}

impl Drop for External {
    fn drop(&mut self) {
        if !matches!(self.child.try_wait(), Ok(Some(_))) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        let _ = std::fs::remove_file(&self.path);
    }
}
