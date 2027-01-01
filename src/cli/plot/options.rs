//! Build data-only Apache ECharts options. Numeric series, labels and legends
//! are JSON data, including when a column name looks like JavaScript or HTML.
use super::PlotArgs;
use crate::plot::Dataset;
use anyhow::Result;
use serde_json::Value;

pub(super) fn encode(option: &Value) -> Result<Vec<u8>> {
    let bytes = serde_json::to_vec(option)?;
    anyhow::ensure!(
        bytes.len() <= crate::view_ipc::MAX_CHART_BYTES,
        "ECharts option exceeds 8 MiB"
    );
    Ok(bytes)
}

pub(super) fn build(args: &PlotArgs, input: &str) -> Result<Value> {
    let kind = args.kind.as_str();
    if kind == "echarts" {
        return crate::view_ipc::chart_option(input.as_bytes());
    }
    let data = crate::plot::parse_bounded(input, args.x.as_deref(), &args.y, 1_000_000)
        .map_err(anyhow::Error::msg)?;
    from_data(args, data)
}

pub(super) fn from_data(args: &PlotArgs, data: Dataset) -> Result<Value> {
    crate::plot::interactive_option(&args.kind, args.title.as_deref(), data)
}
