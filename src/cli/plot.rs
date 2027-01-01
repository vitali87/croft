//! `croft plot` turns piped data into inline images, text, interactive charts or PNGs.

use super::*;

mod live;
mod options;
mod png;

#[derive(clap::Args, Debug)]
pub struct PlotArgs {
    /// Chart shape. Inline supports line, bar, spark and hist.
    /// Scatter, area, heatmap, candlestick (OHLC), dashboard and echarts
    /// (a JSON option) automatically open an interactive chart.
    #[arg(long = "type", default_value = "line")]
    kind: String,
    /// Label column name or zero-based index.
    #[arg(long)]
    x: Option<String>,
    /// Series column. Repeat to select several. Defaults to every numeric column.
    #[arg(long)]
    y: Vec<String>,
    #[arg(long)]
    title: Option<String>,
    /// Inline width in terminal columns.
    #[arg(long, default_value_t = 60)]
    width: u16,
    /// Inline height in terminal rows.
    #[arg(long, default_value_t = 15)]
    height: u16,
    /// Always print the text chart, even where an image would render.
    #[arg(long, conflicts_with_all = ["interactive", "live", "print_option"])]
    text: bool,
    /// Open an interactive TGK chart in a Croft split or the current terminal.
    #[arg(short, long)]
    interactive: bool,
    /// Stream rows into an interactive chart. For echarts, pass one option per line.
    #[arg(long)]
    live: bool,
    /// Number of rows to retain with --live (1 to 4096).
    #[arg(long, requires="live", default_value_t = 256, value_parser=clap::value_parser!(u16).range(1..=4096))]
    window: u16,
    /// Write ECharts JSON to stdout instead of starting a renderer.
    #[arg(long, conflicts_with = "interactive")]
    print_option: bool,
    /// Save a PNG with TGK. Use a new filename or - for piped output.
    #[arg(short, long, value_name = "PNG", conflicts_with_all = [
        "interactive", "live", "text", "print_option", "width", "height"
    ])]
    output: Option<PathBuf>,
    /// PNG size in pixels. Defaults to 1280x720, up to 4096 per edge and 8,388,608 pixels.
    #[arg(long, requires = "output", value_name = "WIDTHxHEIGHT", value_parser = png::viewport)]
    viewport: Option<(u32, u32)>,
    /// ECharts drawing backend for PNG export. Defaults to canvas.
    #[arg(long, requires = "output", value_parser = ["canvas", "svg"])]
    renderer: Option<String>,
}

/// Parse and draw stdin. The original shapes keep their inline or text
/// output by default. Interactive charts and PNGs use TGK. `--print-option`
/// exports the data without launching a renderer.
pub(super) fn plot(mut args: PlotArgs) -> Result<()> {
    args.kind = args.kind.trim().to_ascii_lowercase();
    if args.kind == "bars" {
        args.kind = "bar".into();
    }
    if !args.text
        && (args.interactive
            || args.live
            || args.print_option
            || args.output.is_some()
            || matches!(
                args.kind.as_str(),
                "scatter" | "area" | "heatmap" | "candlestick" | "ohlc" | "dashboard" | "echarts"
            ))
    {
        return live::render(&args);
    }
    static_plot(
        &args.kind,
        args.x.as_deref(),
        &args.y,
        args.title.as_deref(),
        args.width,
        args.height,
        args.text,
    )
}

/// `croft plot` (#361): parse stdin, draw, and print either an inline image
/// or the text chart. The image path is taken only when the terminal
/// advertises an inline protocol in the environment (iTerm2/Kitty); the
/// sixel DA1 probe needs a raw-mode tty on stdin, and stdin is the data
/// pipe here, so sixel hosts get the text chart. Everything else, and
/// `--text`, gets braille/blocks.
/// Exit 1 with the parse error on bad input rather than drawing a blank.
fn static_plot(
    kind: &str,
    x: Option<&str>,
    y: &[String],
    title: Option<&str>,
    width: u16,
    height: u16,
    text_only: bool,
) -> Result<()> {
    use std::io::{IsTerminal, Read, Write};
    let kind: crate::plot::ChartKind = kind.parse().map_err(|e: String| anyhow::anyhow!(e))?;
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .context("reading stdin")?;
    let dataset = crate::plot::parse(&input, x, y).map_err(|e| anyhow::anyhow!(e))?;
    if dataset.is_empty() {
        anyhow::bail!("no rows to plot");
    }
    let rows = if kind == crate::plot::ChartKind::Spark {
        1
    } else {
        height
    };
    let mut out = std::io::stdout();
    if !text_only && out.is_terminal() {
        let protocol = crate::iterm2_inline::detect_inline_image_protocol();
        if protocol != crate::iterm2_inline::InlineImageProtocol::None {
            let palette = plot_palette();
            // Cells are roughly 1:2, so the raster keeps the on-screen aspect.
            let svg = crate::plot::svg(
                &dataset,
                kind,
                title,
                width as u32 * 10,
                rows as u32 * 20,
                &palette,
            );
            let (png, _, _) =
                crate::svg::rasterize(svg.as_bytes()).map_err(|e| anyhow::anyhow!(e))?;
            if let Some(seq) = crate::iterm2_inline::build_inline_image(
                protocol,
                &png,
                width,
                rows,
                true,
                crate::iterm2_inline::KITTY_ID_PLOT,
            ) {
                out.write_all(seq.as_bytes())?;
                // Kitty leaves the cursor on the image's first row (C=1):
                // newlines, not a cursor-down, so an image emitted near the
                // bottom scrolls up instead of the prompt landing on it.
                if protocol == crate::iterm2_inline::InlineImageProtocol::Kitty {
                    out.write_all("\n".repeat(rows as usize).as_bytes())?;
                } else {
                    out.write_all(b"\n")?;
                }
                return out.flush().context("writing the chart");
            }
        }
    }
    let use_color = out.is_terminal() && std::env::var_os("NO_COLOR").is_none();
    out.write_all(
        crate::plot::text_styled(&dataset, kind, title, width, rows, use_color).as_bytes(),
    )?;
    out.flush().context("writing the chart")
}

/// The chart palette from the active theme: its editor background and
/// accent, with the rest of the series colours fixed so they stay
/// distinguishable on any background.
pub(super) fn plot_palette() -> crate::plot::Palette {
    let mut palette = crate::plot::Palette::default();
    if let Ok(prefs) = crate::prefs::Prefs::load(&crate::prefs::config_path()) {
        let theme = prefs.theme();
        palette.background = theme.editor_bg_rgb();
        palette.series[0] = theme.accent_rgb();
    }
    palette
}
