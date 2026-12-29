//! What the user sets about the window: `window.toml` in croft's config
//! folder.

use std::path::PathBuf;

#[derive(Debug, PartialEq, serde::Deserialize)]
#[serde(default)]
pub struct Settings {
    /// The font's family; without one, the first found of a list.
    pub font: Option<String>,
    /// In points.
    pub font_size: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            font: None,
            font_size: 13.0,
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        let text = path().and_then(|path| std::fs::read_to_string(path).ok());
        text.map(|text| Self::parse(&text)).unwrap_or_default()
    }

    fn parse(text: &str) -> Self {
        toml::from_str(text).unwrap_or_else(|e| {
            eprintln!("croft-app: window.toml is not used: {e}");
            Self::default()
        })
    }
}

/// Where croft keeps its settings, as `paths::config_dir` there has it.
fn path() -> Option<PathBuf> {
    let set = |name| std::env::var_os(name).filter(|dir| !dir.is_empty());
    let config = set("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(set("HOME")?).join(".config")))?;
    Some(config.join("croft/window.toml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_left_out_keeps_its_default() {
        let settings = Settings::parse("font = \"Menlo\"");
        assert_eq!(settings.font.as_deref(), Some("Menlo"));
        assert_eq!(settings.font_size, 13.0);
        assert_eq!(Settings::parse("font_size = 16").font_size, 16.0);
        assert_eq!(Settings::parse("font_size = \"x\""), Settings::default());
    }
}
