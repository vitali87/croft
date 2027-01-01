//! Headless chart export. The renderer sees the chart and a pipe, never the
//! destination path. Publish the completed PNG only after a successful decode.
use super::{PlotArgs, options};
use crate::proc::{self, Apart, Bounded, Keep, RunError};
use anyhow::{Context, Result, anyhow, ensure};
use image::{ImageFormat, ImageReader};
use serde_json::Value;
use std::io::{self, Cursor, IsTerminal, Write};
use std::path::Path;
use std::time::Duration;

pub(super) fn viewport(raw: &str) -> Result<(u32, u32), &'static str> {
    const SIZE: &str =
        "use WIDTHxHEIGHT with 1 to 4096 pixels per edge and at most 8,388,608 pixels";
    let (w, h) = raw.split_once('x').ok_or(SIZE)?;
    let edge = |s: &str| {
        s.parse::<u32>()
            .ok()
            .filter(|n| (1..=4096).contains(n))
            .ok_or(SIZE)
    };
    let (w, h) = (edge(w)?, edge(h)?);
    if w * h > 8 * 1024 * 1024 {
        return Err(SIZE);
    }
    Ok((w, h))
}

pub(super) fn save(args: &PlotArgs, path: &Path, mut option: Value) -> Result<()> {
    let pipe = path == Path::new("-");
    if pipe {
        ensure!(
            !io::stdout().is_terminal(),
            "Pipe the PNG to another program or use --output FILE"
        );
    } else {
        match path.symlink_metadata() {
            Ok(_) => anyhow::bail!("Output already exists. Choose a new PNG filename"),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e).context("Checking PNG destination"),
        }
    }
    // Keep custom options intact, including zoom bounds selected by their author.
    if args.kind != "echarts"
        && let Some(fields) = option.as_object_mut()
    {
        fields.remove("toolbox");
        fields.remove("dataZoom");
        if let Some(map) = fields.get_mut("visualMap")
            && let (Some(lo), Some(hi)) = (map["min"].as_f64(), map["max"].as_f64())
        {
            // The interactive handles supply the labels in a live heatmap.
            map["calculable"] = Value::Bool(false);
            map["text"] = serde_json::json!(crate::plot::format_axis(&[hi, lo]));
        }
    }
    let bytes = options::encode(&option)?;
    let (w, h) = args.viewport.unwrap_or((1280, 720));
    let png = render(&bytes, w, h, args.renderer.as_deref().unwrap_or("canvas"))?;
    if pipe {
        let mut out = io::stdout().lock();
        out.write_all(&png)?;
        out.flush()?;
    } else {
        crate::private_file::create_private_atomically(path, &png)?;
    }
    Ok(())
}

fn render(option: &[u8], w: u32, h: u32, renderer: &str) -> Result<Vec<u8>> {
    let tg = std::env::var_os("CROFT_TG").unwrap_or_else(|| proc::program("tg"));
    let mut command = proc::command_at("tg", tg);
    // Bounded installs a fresh pipe as stdout even when Croft runs in a terminal.
    command
        .args([
            "--scale",
            "1",
            "chart",
            "--output",
            "/dev/stdout",
            "--viewport",
        ])
        .arg(format!("{w}x{h}"))
        .args(["--renderer", renderer, "-"]);
    let result = Bounded {
        stdout: Keep::All {
            cap: (w * h) as usize * 5 + 1024 * 1024,
        },
        stderr: Keep::Nothing,
        apart: Apart::Session,
        limit: Duration::from_secs(20),
        retry_busy: true,
    }
    .run_fed(&mut command, option)
    .map_err(|e| match e {
        RunError::Spawn(_) => {
            anyhow!("Cannot start TGK. Install it or set CROFT_TG to its executable")
        }
        RunError::TimedOut => anyhow!("TGK chart export timed out after 20 seconds"),
        RunError::TooLong { .. } => anyhow!("TGK returned an oversized PNG"),
        RunError::Wait(e) | RunError::Pipe(e) => anyhow!(e).context("Running TGK chart export"),
    })?;
    ensure!(
        result.status.success() && result.took_input,
        "TGK chart export failed. Check the chart and run croft preview doctor"
    );
    let png = result.stdout.into_bytes();
    // A decoder can stop after the last row. Require the complete, fixed
    // zero-length IEND chunk and its CRC at the end of the pipe as well.
    ensure!(
        png.ends_with(b"\0\0\0\0IEND\xae\x42\x60\x82"),
        "Incomplete PNG or unexpected output from TGK"
    );
    let mut reader = ImageReader::with_format(Cursor::new(&png), ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(w);
    limits.max_image_height = Some(h);
    limits.max_alloc = Some(80 * 1024 * 1024);
    reader.limits(limits);
    let frame = reader.decode().context("Invalid PNG from TGK")?;
    ensure!(
        frame.width() == w && frame.height() == h,
        "Expected a {w}x{h} PNG from TGK"
    );
    Ok(png)
}
