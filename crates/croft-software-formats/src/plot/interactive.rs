//! Shared chart options for the spreadsheet grid and the plot command.
use super::{Dataset, Series};
use anyhow::{Result, ensure};
use serde_json::{Value, json};

impl Series {
    /// Use the plot parser for in-memory cells as well. Blank and non-finite
    /// values leave gaps. A mixed text column is not a numeric series.
    pub fn from_cells(name: String, cells: &[String]) -> Option<Self> {
        let values: Vec<_> = cells
            .iter()
            .map(|s| {
                if s.trim().is_empty() {
                    Some(f64::NAN)
                } else {
                    super::parse_number(s)
                }
            })
            .collect::<Option<_>>()?;
        values
            .iter()
            .any(|n| n.is_finite())
            .then_some(Self { name, values })
    }
}

/// A data-only ECharts option, with gaps for absent numeric samples.
pub fn interactive_option(kind: &str, title: Option<&str>, mut data: Dataset) -> Result<Value> {
    let len = data.len();
    ensure!(len > 0, "No data to plot");
    ensure!(
        data.series.iter().all(|s| s.values.len() == len)
            && data
                .labels
                .as_ref()
                .is_none_or(|labels| labels.len() == len),
        "Each series and its labels must have the same number of rows"
    );
    ensure!(
        data.series.len() <= 128 && len.saturating_mul(data.series.len()) <= 250_000,
        "An interactive chart can display up to 128 series and 250,000 values"
    );
    let histogram = matches!(kind, "hist" | "histogram");
    if histogram {
        data = super::histogram(&data, data.len().isqrt().clamp(1, 64));
    }
    let labels = data
        .labels
        .take()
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
    if let Some(title) = title {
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
                // Keep the legend on its own line above the plot in a narrow split.
                let top = if title.is_some() { 36 } else { 26 };
                option["legend"] = json!({"type":"scroll","top":top});
                option["grid"]["top"] = json!(top + 39);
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
    let find = |name: &str| -> Result<_> {
        let mut matches = data
            .series
            .iter()
            .filter(|s| s.name.eq_ignore_ascii_case(name));
        let column = matches.next();
        ensure!(matches.next().is_none(), "Ambiguous {name} price column");
        Ok(column)
    };
    let [open, high, low, close] = match [
        find("open")?,
        find("high")?,
        find("low")?,
        find("close")?,
    ] {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn rates() -> Dataset {
        Dataset {
            labels: Some(vec!["Fri".into(), "Sat".into()]),
            series: [("close", 3.), ("low", 1.), ("open", 2.), ("high", 4.)]
                .map(|(key, value)| Series {
                    name: key.into(),
                    values: vec![value; 2],
                })
                .to_vec(),
        }
    }

    #[test]
    fn a_titled_chart_reserves_separate_space_for_its_legend() {
        let chart = interactive_option("bar", Some("Daily rates"), rates()).unwrap();
        let legend = chart["legend"]["top"].as_u64().unwrap();
        let grid = chart["grid"]["top"].as_u64().unwrap();
        assert!(legend >= 34, "the legend overlaps the chart title");
        assert!(grid >= legend + 30, "the plot overlaps the legend");
        let mut one = rates();
        one.series.truncate(1);
        let chart = interactive_option("line", Some("Daily rates"), one).unwrap();
        assert!(chart.get("legend").is_none());
    }

    #[test]
    fn candles_follow_named_columns_even_out_of_order() {
        let chart = interactive_option("candlestick", Some("Rates"), rates()).unwrap();
        assert_eq!(chart["series"][0]["data"][0], json!([2.0, 3.0, 1.0, 4.0]));
    }

    #[test]
    fn ragged_data_is_rejected_before_indexing_or_labeling_a_chart() {
        let mut data = rates();
        data.labels.as_mut().unwrap().pop();
        assert!(interactive_option("bar", None, data).is_err());
        let mut data = rates();
        data.series[2].values.pop();
        assert!(interactive_option("ohlc", None, data).is_err());
    }

    #[test]
    fn ambiguous_price_columns_do_not_silently_select_the_first() {
        let mut data = rates();
        data.series.push(Series {
            name: "CLOSE".into(),
            values: vec![2.; 2],
        });
        assert!(interactive_option("ohlc", None, data).is_err());
    }
}
