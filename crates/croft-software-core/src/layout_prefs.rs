//! Persisted workbench layout enums shared between preferences and the UI.

/// Which edge the primary side bar (and the activity bar that flanks it) dock
/// to. VS Code's "Primary Side Bar Position". Persisted via `prefs`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SideBarPosition {
    #[default]
    Left,
    Right,
}

/// Horizontal span of the bottom panel (the terminal stack). Mirrors VS
/// Code's "Panel Alignment" (#1429): `Center` (default) spans the editor
/// column; `Left` and `Right` extend the panel under the side bar (and
/// activity bar) on that side; `Justify` stretches the panel across the full
/// content width. Persisted.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PanelAlignment {
    Left,
    #[default]
    Center,
    Right,
    Justify,
}

impl PanelAlignment {
    /// Every alignment with its picker id and label, in the Customize
    /// Layout popup's order (View: Set Panel Alignment…, #852).
    pub const OPTIONS: [(PanelAlignment, &'static str, &'static str); 4] = [
        (PanelAlignment::Left, "left", "Left"),
        (PanelAlignment::Center, "center", "Center"),
        (PanelAlignment::Right, "right", "Right"),
        (PanelAlignment::Justify, "justify", "Justify"),
    ];
}

/// Where the quick input (command palette / Go to File) anchors vertically.
/// VS Code's "Quick Input Position". Persisted.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum QuickInputPosition {
    #[default]
    Top,
    Center,
}

impl QuickInputPosition {
    /// Both positions with their picker id and label, in the Customize
    /// Layout popup's order (View: Set Quick Input Position…, #852).
    pub const OPTIONS: [(QuickInputPosition, &'static str, &'static str); 2] = [
        (QuickInputPosition::Top, "top", "Top"),
        (QuickInputPosition::Center, "center", "Center"),
    ];
}
