//! Build data-only Apache ECharts options. Numeric series, labels and legends
//! are JSON data, including when a column name looks like JavaScript or HTML.
use super::PlotArgs;
use crate::plot::{Dataset, Series};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

pub(super) fn build(args: &PlotArgs, input: &str) -> Result<Value> {
    let kind = args.kind.as_str();
    if kind == "echarts" {
        return crate::view_ipc::chart_option(input.as_bytes());
    }
    let data = crate::plot::parse_bounded(input, args.x.as_deref(), &args.y, 1_000_000)
        .map_err(anyhow::Error::msg)?;
    from_data(args, data)
}

pub(super) fn from_data(args: &PlotArgs, mut data: Dataset) -> Result<Value> {
    let kind = args.kind.as_str();
    ensure!(
        !data.is_empty() && !data.series.is_empty(),
        "No data to plot"
    );
    ensure!(
        data.series.len() <= 128 && data.len().saturating_mul(data.series.len()) <= 250_000,
        "An interactive chart can display up to 128 series and 250,000 values"
    );
    let histogram = matches!(kind, "hist" | "histogram");
    if histogram {
        data = crate::plot::histogram(&data, data.len().isqrt().clamp(1, 64));
    }
    let labels = data
        .labels
        .clone()
        .unwrap_or_else(|| (1..=data.len()).map(|i| i.to_string()).collect());
    let mut option = json!({
        "animationDuration":350,"animationDurationUpdate":120,
        "tooltip":{"trigger":"axis","renderMode":"richText","confine":true,"axisPointer":{"type":"cross"}},
        "grid":{"left":12,"right":24,"top":65,"bottom":55,"containLabel":true},
        "xAxis":{"type":"category","data":labels},
        "yAxis":{"type":"value","scale":!histogram && kind!="bar"},
        "toolbox":{"right":8,"feature":{"restore":{},"dataZoom":{"yAxisIndex":"none"}}},
        "dataZoom":[{"type":"inside","filterMode":"none"},{"type":"slider","bottom":8,"height":20}],
    });
    if let Some(title) = &args.title {
        option["title"] = json!({"text":title,"left":6,"textStyle":{"fontSize":16}});
    }
    match kind {
        "heatmap" => heatmap(&mut option, &data)?,
        "candlestick" | "ohlc" => candles(&mut option, &data)?,
        "dashboard" => dashboard(&mut option, &data)?,
        "line" | "bar" | "hist" | "histogram" | "scatter" | "area" | "spark" | "sparkline" => {
            let spark = matches!(kind, "spark" | "sparkline");
            let shape = match kind {
                "bar" | "hist" | "histogram" => "bar",
                "scatter" => "scatter",
                _ => "line",
            };
            let mut series = Vec::new();
            for column in &data.series {
                let mut item = json!({"name":column.name,"type":shape,"data":column.values,"showSymbol":data.len()<=48 && !spark});
                if kind == "area" || spark {
                    item["areaStyle"] = json!({"opacity":0.16});
                }
                if histogram {
                    item["barCategoryGap"] = json!("1%");
                }
                series.push(item);
            }
            option["series"] = Value::Array(series);
            if spark {
                option["xAxis"]["show"] = json!(false);
                option["yAxis"]["show"] = json!(false);
                option["grid"] = json!({"left":8,"right":8,"top":38,"bottom":8});
                option["dataZoom"] = json!([{"type":"inside"}]);
            } else if data.series.len() > 1 {
                option["legend"] = json!({"type":"scroll","top":26});
            }
        }
        _ => anyhow::bail!("Unknown chart type {kind:?}. See croft plot --help"),
    }
    Ok(option)
}

fn heatmap(option: &mut Value, data: &Dataset) -> Result<()> {
    let mut cells = Vec::new();
    let (mut min, mut max) = (f64::INFINITY, f64::NEG_INFINITY);
    let mut names = Vec::new();
    for (y, series) in data.series.iter().enumerate() {
        names.push(&series.name);
        for (x, &v) in series.values.iter().enumerate() {
            if v.is_finite() {
                min = min.min(v);
                max = max.max(v);
                cells.push(json!([x, y, v]));
            }
        }
    }
    ensure!(!cells.is_empty(), "Heatmap needs at least one finite value");
    option["tooltip"]["trigger"] = json!("item");
    option["grid"]["bottom"] = json!(100);
    option["yAxis"] = json!({"type":"category","data":names});
    option["visualMap"] = json!({"min":min,"max":max,"calculable":true,"orient":"horizontal","bottom":40,"left":"center",
        "inRange":{"color":["#edf5ff","#85ccdf","#357abe","#463575"]}});
    option["series"] = json!([{"type":"heatmap","data":cells}]);
    Ok(())
}

fn candles(option: &mut Value, data: &Dataset) -> Result<()> {
    let find = |name: &str| {
        data.series
            .iter()
            .find(|s| s.name.eq_ignore_ascii_case(name))
    };
    let [open, high, low, close] = match ["open", "high", "low", "close"].map(find) {
        [Some(o), Some(h), Some(l), Some(c)] => [o, h, l, c],
        [None, None, None, None] if data.series.len() == 4 => [
            &data.series[0],
            &data.series[1],
            &data.series[2],
            &data.series[3],
        ],
        _ => anyhow::bail!(
            "Candlesticks need open, high, low and close columns in the input or four --y selections in OHLC order"
        ),
    };
    let mut candles = Vec::new();
    for i in 0..data.len() {
        let [o, h, l, c] = [open, high, low, close].map(|s| s.values[i]);
        ensure!(
            [o, h, l, c].iter().all(|v| v.is_finite()) && l <= o.min(c) && o.max(c) <= h,
            "Invalid OHLC values in row {}",
            i + 1
        );
        // ECharts takes open, close, low, high, unlike the input convention.
        candles.push([o, c, l, h]);
    }
    option["series"] = json!([{"type":"candlestick","name":"OHLC","data":candles}]);
    Ok(())
}

fn dashboard(option: &mut Value, data: &Dataset) -> Result<()> {
    let count = data.series.len();
    ensure!(count <= 8, "Choose at most eight dashboard series with --y");
    let mut grids = Vec::new();
    let mut axis = Vec::new();
    let mut vertical = Vec::new();
    let mut series = Vec::new();
    let step = 78.0 / count as f64;
    for (i, Series { name, values }) in data.series.iter().enumerate() {
        grids.push(
            json!({"top":format!("{}%",11.+i as f64*step),"height":format!("{}%",step-4.),
            "left":68,"right":24}),
        );
        let mut x = option["xAxis"].clone();
        x["gridIndex"] = json!(i);
        x["axisLabel"] = json!({"show":i+1==count});
        axis.push(x);
        vertical.push(
            json!({"type":"value","gridIndex":i,"name":name,"scale":true,
            "nameLocation":"middle","nameRotate":90,"nameGap":42,
            "nameTruncate":{"maxWidth":(280/count).clamp(28,120)},
            "splitNumber":if count>3 {2}else{4},"axisLabel":{"hideOverlap":true}}),
        );
        series.push(json!({"type":"line","name":name,"xAxisIndex":i,"yAxisIndex":i,"data":values,"showSymbol":false}));
    }
    option["grid"] = Value::Array(grids);
    option["xAxis"] = Value::Array(axis);
    option["yAxis"] = Value::Array(vertical);
    option["series"] = Value::Array(series);
    option["axisPointer"] = json!({"link":[{"xAxisIndex":"all"}]});
    for zoom in option["dataZoom"].as_array_mut().unwrap() {
        zoom["xAxisIndex"] = json!((0..count).collect::<Vec<_>>());
    }
    Ok(())
}
