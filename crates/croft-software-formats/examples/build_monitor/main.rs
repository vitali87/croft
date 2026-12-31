//! A self-contained sample extension. See docs/EXTENSIONS.md for installation.
use croft_software_formats::ext_proto::{
    FileSource, OpenWebview, Webview, WebviewMessage, WebviewReply, serve,
};
use serde_json::json;

struct Builds;

impl FileSource for Builds {
    fn open_webview(&mut self, ask: &OpenWebview) -> Result<Webview, String> {
        if ask.panel != "history" {
            return Err("Unknown panel".into());
        }
        Ok(Webview {
            html: include_str!("history.html").into(),
        })
    }

    fn webview_message(&mut self, ask: &WebviewMessage) -> Result<WebviewReply, String> {
        // Treat the page as untrusted input. It can choose a run, never a command.
        if ask.panel != "history" {
            return Err("Unknown panel".into());
        }
        let (summary, seconds) = match ask.body.as_u64() {
            Some(818) => ("Initial build", [102, 42, 9]),
            Some(819) => ("Cache dependencies", [58, 39, 8]),
            Some(820) => ("Reuse test binaries", [38, 31, 7]),
            _ => return Err("Unknown run".into()),
        };
        Ok(WebviewReply {
            body: json!({"summary":summary,"seconds":seconds}),
        })
    }
}

fn main() -> std::io::Result<()> {
    serve(std::io::stdin().lock(), std::io::stdout(), &mut Builds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_panel_asks_for_specific_runs_and_displays_their_stages() {
        let mut ask = OpenWebview {
            panel: "history".into(),
            instance: "tab".into(),
        };
        let html = Builds.open_webview(&ask).unwrap().html;
        assert!(html.contains("croft.postMessage"));
        let mut query = WebviewMessage {
            panel: ask.panel.clone(),
            instance: ask.instance.clone(),
            body: json!(818),
        };
        assert_eq!(
            Builds.webview_message(&query).unwrap().body["seconds"],
            json!([102, 42, 9])
        );
        query.body = json!(820);
        assert_eq!(
            Builds.webview_message(&query).unwrap().body["seconds"],
            json!([38, 31, 7])
        );
        ask.panel = "unknown".into();
        assert!(Builds.open_webview(&ask).is_err());
    }

    #[test]
    fn other_panels_unknown_runs_and_non_numeric_input_are_refused() {
        let mut ask = WebviewMessage {
            panel: "other".into(),
            instance: "tab".into(),
            body: json!(819),
        };
        assert!(Builds.webview_message(&ask).is_err());
        ask.panel = "history".into();
        for bad in [json!("819"), json!(null), json!(821), json!(0)] {
            ask.body = bad;
            assert!(Builds.webview_message(&ask).is_err());
        }
    }
}
