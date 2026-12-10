//! Color theme for the IDE chrome.
//!
//! croft mimics VS Code, where the user picks a "Color Theme". The first-party
//! themes (Croft Loch and Croft Black on `#000000`, Croft Dark `#1e222e`) ship
//! as data in a bundled extension manifest
//! (`assets/extensions/themes/extension.toml`, baked into the binary), and a
//! third party adds a theme by dropping another `[[themes]]` block into
//! `~/.config/croft/extensions/`. A `Theme` is just the parsed palette;
//! [`Theme::LOCH`] is the default and a const fallback so croft is never
//! themeless even if every manifest is missing or unparseable.
//!
//! The active theme drives every surface that paints an explicit background
//! instead of inheriting the iTerm2 session background: the editor canvases,
//! the baked activity-bar icons, the welcome hero raster, and the `SetColors`
//! sequence. Surfaces that paint `Color::Reset` inherit the session background,
//! so flipping `SetColors` recolors them for free.

use std::sync::OnceLock;

use ratatui::style::Color;

mod tones;
pub use tones::{Tones, tones};

/// VS Code's default dark terminal ANSI palette (the `terminal.ansi*` colors
/// of the Dark+ theme): black, red, green, yellow, blue, magenta, cyan,
/// white, then the bright variants. The base for every croft theme that does
/// not override it with a 16-entry `ansi` array in its `[[themes]]` manifest
/// block, so terminal panes render the same on every host terminal instead
/// of inheriting whatever palette the host happens to use.
pub const VSCODE_ANSI: [(u8, u8, u8); 16] = [
    (0x00, 0x00, 0x00),
    (0xcd, 0x31, 0x31),
    (0x0d, 0xbc, 0x79),
    (0xe5, 0xe5, 0x10),
    (0x24, 0x72, 0xc8),
    (0xbc, 0x3f, 0xbc),
    (0x11, 0xa8, 0xcd),
    (0xe5, 0xe5, 0xe5),
    (0x66, 0x66, 0x66),
    (0xf1, 0x4c, 0x4c),
    (0x23, 0xd1, 0x8b),
    (0xf5, 0xf5, 0x43),
    (0x3b, 0x8e, 0xea),
    (0xd6, 0x70, 0xd6),
    (0x29, 0xb8, 0xdb),
    (0xe5, 0xe5, 0xe5),
];

/// Logo orange (#e97c41), sampled from `assets/logo.png`: the colour of the
/// `<>` angle brackets in the "cr<>ft" wordmark. Also the Extensions panel's
/// trash button — the warm complement to the teal brand gradient.
pub(crate) const BRAND_ORANGE: Color = Color::Rgb(0xe9, 0x7c, 0x41);

/// The eight syntax-highlight colors a theme paints code with, shared by the
/// tree-sitter highlighter and the LSP semantic-token overlay (both funnel
/// through `highlight::style_for_name`). Grouped by role the way editor themes
/// publish their palettes: comment, keyword, string, constant (numbers /
/// booleans / consts / parameters), function (calls / methods / properties),
/// type (types / namespaces), tag (attributes / JSX tags / builtins), and the
/// default foreground for plain identifiers, operators, and punctuation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SyntaxPalette {
    pub comment: (u8, u8, u8),
    pub keyword: (u8, u8, u8),
    pub string: (u8, u8, u8),
    pub constant: (u8, u8, u8),
    pub function: (u8, u8, u8),
    pub type_: (u8, u8, u8),
    pub tag: (u8, u8, u8),
    pub fg: (u8, u8, u8),
}

impl SyntaxPalette {
    /// The historical Base16-Ocean-Dark palette, inlined from the old hardcoded
    /// `style_for_name` arms. The default for Croft Black / Croft Dark (Blue)
    /// and for any theme that omits per-color `syn_*` fields, so no theme is
    /// ever code-colorless and the built-ins render byte-for-byte as before.
    pub const BASE16: SyntaxPalette = SyntaxPalette {
        comment: (0x65, 0x73, 0x7e),
        keyword: (0xb4, 0x8e, 0xad),
        string: (0xa3, 0xbe, 0x8c),
        constant: (0xd0, 0x87, 0x70),
        function: (0x8f, 0xa1, 0xb3),
        type_: (0xeb, 0xcb, 0x8b),
        tag: (0xbf, 0x61, 0x6a),
        fg: (0xc0, 0xc5, 0xce),
    };

    /// Croft Loch's code palette, tuned for its pure black canvas and teal
    /// accent rather than Base16 Ocean's slate (#2b303b), where function
    /// blue-grey and plain identifiers blurred together. Every role clears
    /// 4.5:1 on #000 (comment 4.7, tag 8.8, the rest 10 to 14.7); hues stay
    /// clear of the accent so teal keeps meaning focus, and the warm
    /// constant is a relative of the brand orange.
    pub const LOCH: SyntaxPalette = SyntaxPalette {
        comment: (0x6a, 0x7a, 0x78),
        keyword: (0xc3, 0xa6, 0xf2),
        string: (0xa9, 0xd1, 0x8e),
        constant: (0xf2, 0xa0, 0x72),
        function: (0x7c, 0xc4, 0xe8),
        type_: (0xe8, 0xcc, 0x8c),
        tag: (0xf0, 0x8c, 0x8c),
        fg: (0xd3, 0xd9, 0xd8),
    };

    /// Croft Present's code palette: Croft Loch's tones with a hair
    /// brighter comment ink so every role clears 4.5:1 even over the brightest
    /// top-left teal and bottom-right amber corners of the ambient glow.
    pub const PRESENT: SyntaxPalette = SyntaxPalette {
        comment: (0x7e, 0x90, 0x8e),
        ..SyntaxPalette::LOCH
    };
}

/// The layered surfaces a `surfaces` theme paints in place of pane boxes
/// (Croft Loch): the code canvas is the theme background, and these are the
/// tones around it, VS Code's 2026 structure of editor, side bar and widget
/// backgrounds with one border colour where they meet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Surfaces {
    /// Side bar, activity bar, tab strip, panel title row and status bar.
    pub chrome: (u8, u8, u8),
    /// Command Palette, pickers, menus and popups.
    pub raised: (u8, u8, u8),
    /// The one-eighth-cell seam drawn where two surfaces meet.
    pub hairline: (u8, u8, u8),
    /// Labels, inactive titles and status items.
    pub muted: (u8, u8, u8),
}

impl Surfaces {
    /// [`Surfaces::chrome`] as a cell color.
    pub fn chrome(self) -> Color {
        rgb(self.chrome)
    }

    /// [`Surfaces::raised`] as a cell color.
    pub fn raised(self) -> Color {
        rgb(self.raised)
    }

    /// [`Surfaces::hairline`] as a cell color.
    pub fn hairline(self) -> Color {
        rgb(self.hairline)
    }

    /// [`Surfaces::muted`] as a cell color.
    pub fn muted(self) -> Color {
        rgb(self.muted)
    }
}

/// Dual-corner radial ambient glow painted across pane backgrounds
/// (Croft Present): a cool teal aura anchored at the top-left and a
/// warm amber aura anchored at the bottom-right, settling to the obsidian
/// canvas through the middle. Evaluated per cell with a C2-smooth polynomial
/// radial kernel `(1 - d^2)^3` (zero `sqrt` calls, zero allocations).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AmbientGlow {
    /// Peak additive RGB of the top-left radial glow on pure black.
    pub top_left: (u8, u8, u8),
    /// Peak additive RGB of the bottom-right radial glow on pure black.
    pub bottom_right: (u8, u8, u8),
}

impl AmbientGlow {
    /// Croft's presentation glow: cool teal in the top-left and warm amber
    /// (a low-intensity relative of [`BRAND_ORANGE`]) in the bottom-right.
    pub const DEFAULT: AmbientGlow = AmbientGlow {
        top_left: (0x10, 0x28, 0x26),
        bottom_right: (0x24, 0x14, 0x0a),
    };

    /// Smooth C2 radial falloff in `0.0..=1.0` for normalized offset `(dx, dy)`
    /// from a glow center (`0.0` outside the unit ellipse, `1.0` at center).
    #[inline]
    fn radial_weight(dx: f32, dy: f32) -> f32 {
        let d2 = dx * dx + dy * dy;
        if d2 >= 1.0 {
            0.0
        } else {
            let w = 1.0 - d2;
            w * w * w
        }
    }

    /// Sample the additive glow RGB at normalized frame coordinates
    /// `u, v in 0.0..=1.0` (top-left `(0, 0)` to bottom-right `(1, 1)`).
    #[inline]
    pub fn sample(self, u: f32, v: f32) -> (u8, u8, u8) {
        let w_tl = Self::radial_weight((u - 0.14) / 0.62, (v - 0.06) / 0.68);
        let w_br = Self::radial_weight((u - 0.88) / 0.66, (v - 0.94) / 0.68);
        let ch = |tl: u8, br: u8| {
            (f32::from(tl) * w_tl + f32::from(br) * w_br)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        (
            ch(self.top_left.0, self.bottom_right.0),
            ch(self.top_left.1, self.bottom_right.1),
            ch(self.top_left.2, self.bottom_right.2),
        )
    }

    /// Apply the ambient glow at `(u, v)` onto a resting surface color `base`
    /// scaled by `strength` (`1.0` on the obsidian canvas, attenuated on
    /// elevated chrome so surface separation stays crisp everywhere).
    #[inline]
    pub fn apply_to_surface(
        self,
        base: (u8, u8, u8),
        u: f32,
        v: f32,
        strength: f32,
    ) -> (u8, u8, u8) {
        let g = self.sample(u, v);
        let add = |b: u8, d: u8| {
            (f32::from(b) + f32::from(d) * strength)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        (add(base.0, g.0), add(base.1, g.1), add(base.2, g.2))
    }
}

/// A complete IDE color palette. `Copy` and cheap to pass by value: the strings
/// are interned to `&'static` when loaded from a manifest, and the colors are
/// plain bytes. Equality is by value, so a registry-loaded theme compares equal
/// to the matching [`Theme::LOCH`]/[`Theme::PRESENT`]/[`Theme::BLACK`]/[`Theme::DARK_BLUE`] const.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    id: &'static str,
    label: &'static str,
    bg: (u8, u8, u8),
    accent: (u8, u8, u8),
    selection: (u8, u8, u8),
    search: (u8, u8, u8),
    button: (u8, u8, u8),
    gradient: bool,
    osk_key: (u8, u8, u8),
    osk_special: (u8, u8, u8),
    osk_armed: (u8, u8, u8),
    /// The 16 ANSI terminal colors (black..bright white) panes render with.
    ansi: [(u8, u8, u8); 16],
    /// The code-highlight palette (defaults to [`SyntaxPalette::BASE16`]).
    syntax: SyntaxPalette,
    /// Tab-strip chrome (the editor tab bar). Explicit for the two built-ins
    /// (byte-for-byte the historical constants); derived from the palette in
    /// [`Theme::from_decl`] for themes that don't declare them.
    tab_strip: (u8, u8, u8),
    tab_inactive: (u8, u8, u8),
    tab_active: (u8, u8, u8),
    tab_hover: (u8, u8, u8),
    tab_pill: (u8, u8, u8),
    /// A high contrast theme (#1548): see [`Theme::high_contrast`].
    high_contrast: bool,
    /// Layered surfaces instead of boxed panes: see [`Theme::surfaces`].
    surfaces: Option<Surfaces>,
    /// Dual-corner radial ambient glow across pane backgrounds: see
    /// [`Theme::ambient_glow`].
    ambient_glow: Option<AmbientGlow>,
}

impl Theme {
    /// Croft Black — the OLED-friendly boxed look. Values mirror the bundled
    /// manifest (the gradient brand consts from `src/gradient.rs` inlined).
    pub const BLACK: Theme = Theme {
        id: "black",
        label: "Croft Black",
        bg: (0x00, 0x00, 0x00),
        accent: (0x4f, 0xb1, 0xa6),
        selection: (0x26, 0x4f, 0x4a),
        search: (0x14, 0x14, 0x14),
        button: (0x0e, 0x7e, 0x76),
        gradient: true,
        osk_key: (0x20, 0x24, 0x2b),
        osk_special: (0x14, 0x16, 0x1b),
        osk_armed: (0x0e, 0x7e, 0x76),
        ansi: VSCODE_ANSI,
        syntax: SyntaxPalette::BASE16,
        tab_strip: (0x1f, 0x24, 0x36),
        tab_inactive: (0x2a, 0x2f, 0x3e),
        // The teal selection fill (gradient::POPUP_SEL_BG) as the active chip,
        // with the brighter teal hover pill; both inlined from the old
        // brand-branch constants in src/widgets/editor.rs.
        tab_active: (0x26, 0x4f, 0x4a),
        tab_hover: (0x2f, 0x35, 0x50),
        tab_pill: (0x3c, 0x8a, 0x7e),
        high_contrast: false,
        surfaces: None,
        ambient_glow: None,
    };

    /// Croft Loch — the default: Croft Black's canvas and teal drawn as
    /// layered surfaces, and the const fallback used when no manifest theme
    /// is available. Values mirror the bundled manifest.
    pub const LOCH: Theme = Theme {
        id: "loch",
        label: "Croft Loch",
        bg: (0x00, 0x00, 0x00),
        accent: (0x4f, 0xb1, 0xa6),
        selection: (0x26, 0x4f, 0x4a),
        search: (0x0b, 0x0d, 0x0e),
        button: (0x0e, 0x7e, 0x76),
        gradient: true,
        osk_key: (0x20, 0x24, 0x2b),
        osk_special: (0x14, 0x16, 0x1b),
        osk_armed: (0x0e, 0x7e, 0x76),
        ansi: VSCODE_ANSI,
        syntax: SyntaxPalette::LOCH,
        tab_strip: (0x0e, 0x10, 0x11),
        tab_inactive: (0x0e, 0x10, 0x11),
        tab_active: (0x00, 0x00, 0x00),
        // Hover is a neutral lift, never the accent: the strip's chrome
        // lifted 5.5% toward white (`Tones::hover_on`), and the close pill a
        // keycap step above that.
        tab_hover: (0x1b, 0x1d, 0x1e),
        tab_pill: (0x2e, 0x30, 0x31),
        high_contrast: false,
        surfaces: Some(Surfaces {
            chrome: (0x0e, 0x10, 0x11),
            raised: (0x15, 0x18, 0x19),
            hairline: (0x23, 0x28, 0x2a),
            muted: (0x7d, 0x87, 0x86),
        }),
        ambient_glow: None,
    };

    /// Croft Present — Croft's presentation look: layered obsidian
    /// surfaces bathed in a subtle teal-to-amber ambient radial glow across
    /// every pane background, with the brand gradient along the focused pane's
    /// top edge. Values mirror the bundled manifest.
    pub const PRESENT: Theme = Theme {
        id: "present",
        label: "Croft Present",
        bg: (0x00, 0x00, 0x00),
        accent: (0x4f, 0xb1, 0xa6),
        selection: (0x26, 0x4f, 0x4a),
        search: (0x0b, 0x0d, 0x0e),
        button: (0x0e, 0x7e, 0x76),
        gradient: true,
        osk_key: (0x20, 0x24, 0x2b),
        osk_special: (0x14, 0x16, 0x1b),
        osk_armed: (0x0e, 0x7e, 0x76),
        ansi: VSCODE_ANSI,
        syntax: SyntaxPalette::PRESENT,
        tab_strip: (0x0e, 0x10, 0x11),
        tab_inactive: (0x0e, 0x10, 0x11),
        tab_active: (0x00, 0x00, 0x00),
        tab_hover: (0x1b, 0x1d, 0x1e),
        tab_pill: (0x2e, 0x30, 0x31),
        high_contrast: false,
        surfaces: Some(Surfaces {
            chrome: (0x0e, 0x10, 0x11),
            raised: (0x15, 0x18, 0x19),
            hairline: (0x23, 0x28, 0x2a),
            muted: (0x8a, 0x96, 0x95),
        }),
        ambient_glow: Some(AmbientGlow::DEFAULT),
    };

    /// Croft Dark (Blue) — the historical look. Const mirror of the manifest,
    /// for call sites and tests that name it directly.
    pub const DARK_BLUE: Theme = Theme {
        id: "dark-blue",
        label: "Croft Dark (Blue)",
        bg: (0x1e, 0x22, 0x2e),
        accent: (0x4e, 0x9a, 0xff),
        selection: (0x09, 0x4d, 0x77),
        search: (0x23, 0x27, 0x2f),
        button: (0x09, 0x67, 0xb8),
        gradient: false,
        osk_key: (0x3a, 0x40, 0x52),
        osk_special: (0x2c, 0x31, 0x40),
        osk_armed: (0x00, 0x7a, 0xcc),
        ansi: VSCODE_ANSI,
        syntax: SyntaxPalette::BASE16,
        // The historical navy chip look.
        tab_strip: (0x1f, 0x24, 0x36),
        tab_inactive: (0x2a, 0x2f, 0x3e),
        tab_active: (0x1e, 0x3a, 0x6e),
        tab_hover: (0x34, 0x50, 0x7f),
        tab_pill: (0x4e, 0x9a, 0xff),
        high_contrast: false,
        surfaces: None,
        ambient_glow: None,
    };

    /// Every available theme in pick-list order, loaded once from the bundled +
    /// user extension manifests, skipping any whose contributing extension is
    /// disabled in the Extensions panel (read once at first access, so a toggle
    /// takes effect on the next launch — matching the other extension toggles).
    /// The gear menu's theme picker renders this.
    pub fn all() -> &'static [Theme] {
        static REGISTRY: OnceLock<Vec<Theme>> = OnceLock::new();
        REGISTRY.get_or_init(|| {
            let mut sources: Vec<String> = crate::lsp::manifest::BUNDLED_MANIFESTS
                .iter()
                .map(|s| s.to_string())
                .collect();
            // Under test the registry must be hermetic: reading the developer's
            // real ~/.config/croft (user extensions + disabled set) made this
            // process-wide cache depend on machine state and on which test
            // touched it first. Tests see only the bundled themes.
            let disabled = if cfg!(test) {
                std::collections::BTreeSet::new()
            } else {
                sources.extend(crate::lsp::manifest::read_extension_sources(
                    &crate::lsp::manifest::user_extensions_dir(),
                ));
                crate::prefs::Prefs::load_or_default().disabled_extensions
            };
            let themes: Vec<Theme> = sources
                .iter()
                .filter_map(|s| crate::lsp::manifest::parse(s).ok())
                .filter(|m| !disabled.contains(&m.id))
                .flat_map(|m| m.themes)
                .map(|d| Theme::from_decl(&d))
                .collect();
            // Never empty: fall back to the baked-in const so the picker and
            // `default`/`from_id` always have something even if the themes
            // extension is disabled.
            if themes.is_empty() {
                vec![Theme::LOCH]
            } else {
                themes
            }
        })
    }

    /// Build a theme from a parsed manifest entry, interning its strings and
    /// parsing its `#rrggbb` colors (a bad color degrades to black, not a crash).
    fn from_decl(d: &crate::lsp::manifest::ThemeDecl) -> Theme {
        let accent = parse_hex(&d.accent);
        let selection = parse_hex(&d.selection);
        let search = parse_hex(&d.search);
        // Tab-strip chrome defaults, for themes that declare no explicit tab
        // colors: the strip wears the theme's secondary panel fill, an
        // inactive tab lifts a hair off it, the active tab wears the
        // selection fill, hover tints the strip toward the accent, and the
        // close pill is the accent itself.
        let tab_strip = hex_or(&d.tab_strip, search);
        // An inactive tab lifts off the strip toward white on a dark strip
        // and toward black on a light one, so light manifests that omit
        // tab colors still get visible tabs.
        let tab_lift = if luma(tab_strip) > 128.0 {
            (0x00, 0x00, 0x00)
        } else {
            (0xff, 0xff, 0xff)
        };
        Theme {
            id: intern(&d.id),
            label: intern(&d.label),
            bg: parse_hex(&d.background),
            accent,
            selection,
            search,
            button: parse_hex(&d.button),
            tab_strip,
            tab_inactive: hex_or(&d.tab_inactive, blend(tab_lift, 0.06, tab_strip)),
            tab_active: hex_or(&d.tab_active, selection),
            tab_hover: hex_or(&d.tab_hover, blend(accent, 0.25, tab_strip)),
            tab_pill: hex_or(&d.tab_close_pill, accent),
            high_contrast: d.high_contrast,
            surfaces: d.surfaces.then(|| surfaces_from_decl(d)),
            ambient_glow: d.ambient_glow.then(|| ambient_glow_from_decl(d)),
            gradient: d.gradient,
            osk_key: parse_hex(&d.osk_key),
            osk_special: parse_hex(&d.osk_special),
            osk_armed: parse_hex(&d.osk_armed),
            ansi: if d.ansi.len() == 16 {
                let mut p = VSCODE_ANSI;
                for (slot, hex) in p.iter_mut().zip(&d.ansi) {
                    *slot = parse_hex(hex);
                }
                p
            } else {
                VSCODE_ANSI
            },
            syntax: SyntaxPalette {
                // Each syn_* is optional: an empty string keeps the Base16
                // default for that role, so a theme can override just a few.
                comment: hex_or(&d.syn_comment, SyntaxPalette::BASE16.comment),
                keyword: hex_or(&d.syn_keyword, SyntaxPalette::BASE16.keyword),
                string: hex_or(&d.syn_string, SyntaxPalette::BASE16.string),
                constant: hex_or(&d.syn_constant, SyntaxPalette::BASE16.constant),
                function: hex_or(&d.syn_function, SyntaxPalette::BASE16.function),
                type_: hex_or(&d.syn_type, SyntaxPalette::BASE16.type_),
                tag: hex_or(&d.syn_tag, SyntaxPalette::BASE16.tag),
                fg: hex_or(&d.syn_fg, SyntaxPalette::BASE16.fg),
            },
        }
    }

    /// The default theme: Croft Loch when present, else the first registered,
    /// else the const fallback. Used for a fresh install and as the revert
    /// target when the active theme's extension is disabled/removed.
    pub fn default_theme() -> Theme {
        let all = Theme::all();
        all.iter()
            .find(|t| t.id == Theme::LOCH.id)
            .copied()
            .or_else(|| all.first().copied())
            .unwrap_or(Theme::LOCH)
    }

    /// Resolve a persisted `id` to a theme, falling back to the default for
    /// anything unrecognized (forward/backward-compatible prefs).
    pub fn from_id(id: &str) -> Self {
        let all = Theme::all();
        if let Some(theme) = all.iter().find(|t| t.id == id) {
            return *theme;
        }
        // Keep configs persisted under the old `"presentability"` id loading
        // Croft Present after the rename.
        if id == "presentability"
            && let Some(theme) = all.iter().find(|t| t.id == "present")
        {
            return *theme;
        }
        Theme::default_theme()
    }

    /// Stable on-disk identifier, persisted in the prefs file.
    pub fn id(self) -> &'static str {
        self.id
    }

    /// Human-facing label shown in the theme picker.
    pub fn label(self) -> &'static str {
        self.label
    }

    /// Whether this theme uses the gradient brand chrome (teal accents, the
    /// focused-pane gradient border, popup gradients) vs the flat-accent look.
    /// Replaces the old hardcoded `theme == Black` checks.
    pub fn gradient(self) -> bool {
        self.gradient
    }

    /// True when the editor background is light (luma above the midpoint).
    /// The manifest-driven switch every light-vs-dark derivation branches
    /// on, so a third-party light theme inherits the same treatment as the
    /// built-in Croft Light.
    pub fn is_light(self) -> bool {
        luma(self.bg) > 128.0
    }

    /// Whether overlays (Command Palette, pickers, popups, dialogs) paint a
    /// frame of their own over the line box: the gradient box on a brand
    /// theme, the card edge and shadow on a `surfaces` theme, whether or not
    /// that theme also has the gradient.
    pub fn framed_overlays(self) -> bool {
        self.gradient || self.surfaces.is_some()
    }

    /// Whether this is a high contrast theme (VS Code's Dark / Light High
    /// Contrast, #1548). [`Theme::ui`] then resolves croft's hardcoded
    /// chrome greys to the theme's pure foreground or background and lifts
    /// every other chrome color to 7:1 against the background, so no dim
    /// label or faint border survives into a theme picked to be readable.
    pub fn high_contrast(self) -> bool {
        self.high_contrast
    }

    /// The layered surfaces this theme paints instead of boxed panes (Croft
    /// Loch), or `None` for the boxed look every other theme keeps. With
    /// them, pane widgets paint their one-cell frame as padding in their
    /// surface's tone, the workbench draws a hairline seam where two surfaces
    /// meet, and the focused pane shows a rule along its top edge. Every
    /// rectangle, inset and hit target is the same either way.
    pub fn surfaces(self) -> Option<Surfaces> {
        self.surfaces
    }

    /// Dual-corner radial ambient glow painted across pane backgrounds (Croft
    /// Present), or `None` for a flat background.
    pub fn ambient_glow(self) -> Option<AmbientGlow> {
        self.ambient_glow
    }

    /// Adapt a hardcoded dark-chrome color to the active theme. On every
    /// dark theme but a high contrast or `surfaces` one this is the identity,
    /// so wrapping a legacy constant in `theme.ui(..)` is byte-for-byte
    /// invisible there. A `surfaces` theme moves the navy-tinted chrome
    /// roles onto its own surfaces, light or dark (see `surfaces_role`). On
    /// a light
    /// background the recurring chrome vocabulary (the historical dark
    /// constants that predate theme-driven popups) resolves to its VS Code
    /// Light Modern counterpart, and anything unmapped falls through to a
    /// luminance flip that keeps the hue but lands legibly on white.
    ///
    /// Call sites keep the historical constant in place (`theme.ui(
    /// Color::Rgb(0x16, 0x18, 0x1f))`), which documents the dark rendering
    /// and concentrates all light-theme knowledge here.
    pub fn ui(self, dark: Color) -> Color {
        if self.high_contrast {
            return self.high_contrast_ui(dark);
        }
        if !self.is_light() {
            return match self.surfaces {
                Some(surfaces) => self.surfaces_ui(dark, surfaces),
                None => dark,
            };
        }
        // A light `surfaces` theme takes its declared tones for the chrome
        // roles and VS Code Light Modern's for everything else.
        if let (Some(s), Color::Rgb(r, g, b)) = (self.surfaces, dark)
            && let Some(c) = self.surfaces_role((r, g, b), s)
        {
            return rgb(c);
        }
        light_ui(dark)
    }

    /// Adapt a foreground-only icon color (file-type devicons, folder and
    /// symbol icons) to the active theme (#1024). Unlike [`Theme::ui`], which
    /// must distinguish dark background fills from light foregrounds on light
    /// themes, an icon color is always foreground text — so dark saturated
    /// hues like Python blue (`#3572a5`) or HTML orange (`#e44d26`) keep their
    /// hue and are darkened only as needed to reach readable contrast on light
    /// surfaces instead of being washed into pale background fills.
    pub fn icon_fg(self, dark: Color) -> Color {
        if !self.is_light() {
            return self.ui(dark);
        }
        let Color::Rgb(r, g, b) = dark else {
            return self.ui(dark);
        };
        let ratio = if self.high_contrast { 7.0 } else { 4.5 };
        let bg = if self.high_contrast {
            (0xff, 0xff, 0xff)
        } else {
            self.bg
        };
        // Check against both the editor canvas and the slightly shaded
        // sidebar/status chrome (~9% darker than canvas, e.g. #e8e8e8 on
        // Croft Light) so file icons read cleanly across every light panel.
        let chrome_bg = blend((0x00, 0x00, 0x00), 0.09, bg);
        let raised = raise_contrast((r, g, b), bg, (0x00, 0x00, 0x00), ratio);
        rgb(raise_contrast(raised, chrome_bg, (0x00, 0x00, 0x00), ratio))
    }

    /// [`Theme::ui`] for a dark `surfaces` theme. croft's hardcoded chrome is
    /// a navy-tinted dark vocabulary that predates theme surfaces: its
    /// chrome roles take the theme's own tones (`surfaces_role`), and every
    /// other grey keeps its lightness but trades the navy cast for the
    /// theme's cool neutral. Status hues and named colors pass through.
    fn surfaces_ui(self, dark: Color, s: Surfaces) -> Color {
        let Color::Rgb(r, g, b) = dark else {
            return dark;
        };
        rgb(match self.surfaces_role((r, g, b), s) {
            Some(c) => c,
            None if DIFF_ROW_FILLS.contains(&(r, g, b)) => (r, g, b),
            None if r.max(g).max(b) - r.min(g).min(b) < 0x30 => cool_grey((r, g, b)),
            None => (r, g, b),
        })
    }

    /// The chrome roles in croft's legacy dark vocabulary that a `surfaces`
    /// theme draws from its own palette, light or dark: popup bodies on the
    /// raised surface, borders on the hairline, the navy selected row and
    /// the editor's blue selections on the theme's selection, the navy hover
    /// lifts toward its accent, and the legacy VS Code blue as its accent.
    /// `None` for any other color.
    fn surfaces_role(self, c: (u8, u8, u8), s: Surfaces) -> Option<(u8, u8, u8)> {
        Some(match c {
            // Every popover body on the one raised surface: the palette and
            // menus (0x16181f, 0x1e1e1e), and the hover, completion, details
            // and signature cards (0x1e212a), which used to sit a tone above.
            (0x16, 0x18, 0x1f) | (0x1e, 0x1e, 0x1e) | (0x1e, 0x21, 0x2a) => s.raised,
            (0x3b, 0x42, 0x52) => s.hairline,
            (0x1e, 0x3a, 0x6e) | (0x26, 0x4f, 0x78) | (0x09, 0x4d, 0x77) => self.selection,
            (0x07, 0x33, 0x55) | (0x37, 0x61, 0x8e) => blend(self.selection, 0.7, self.bg),
            (0x34, 0x50, 0x7f) | (0x2f, 0x5a, 0xa8) => blend(self.accent, 0.25, s.chrome),
            (0x4e, 0x9a, 0xff) | (0x88, 0xc0, 0xd0) => self.accent,
            _ => return None,
        })
    }

    /// [`Theme::ui`] for a high contrast theme (#1548). A fill (dark on a
    /// dark theme, light on a light one) that is a grey becomes the
    /// background, so panels and popups sit on pure black or white; a tinted
    /// fill (a selection, a diff band) keeps its hue. A grey foreground
    /// becomes the pure foreground, and a colored one (an accent, a status
    /// hue) is pushed toward it until it reads at 7:1, WCAG's AAA level.
    fn high_contrast_ui(self, dark: Color) -> Color {
        let light = self.is_light();
        let (fg, bg) = if light {
            ((0x00, 0x00, 0x00), (0xff, 0xff, 0xff))
        } else {
            ((0xff, 0xff, 0xff), (0x00, 0x00, 0x00))
        };
        // Light themes take the light adaptation of the dark vocabulary
        // first, so the fill / foreground split below sees light-theme roles.
        // A strongly saturated color outside that vocabulary is a status
        // foreground (the breakpoint red, an error hue): the light fallback
        // would pale it into a grey fill and so into the background, so it
        // goes straight to the contrast lift instead.
        let adapted = match dark {
            Color::Rgb(r, g, b)
                if light
                    && light_vocab((r, g, b)).is_none()
                    && r.max(g).max(b) - r.min(g).min(b) >= 0x80 =>
            {
                return rgb(raise_contrast((r, g, b), bg, fg, 7.0));
            }
            _ if light => light_ui(dark),
            _ => dark,
        };
        let c = match adapted {
            Color::Rgb(r, g, b) => (r, g, b),
            Color::White | Color::Gray | Color::DarkGray => fg,
            Color::Black => bg,
            named => match named_rgb(named) {
                Some(c) => c,
                None => return adapted,
            },
        };
        let (hi, lo) = (c.0.max(c.1).max(c.2), c.0.min(c.1).min(c.2));
        let grey = hi - lo < 0x30 && !DIFF_ROW_FILLS.contains(&c);
        let fill = if light {
            luma(c) > 155.0
        } else {
            luma(c) < 100.0
        };
        rgb(match (fill, grey) {
            (true, true) => bg,
            (true, false) => c,
            (false, true) => fg,
            (false, false) => raise_contrast(c, bg, fg, 7.0),
        })
    }
}

/// The diff view's removed (red) and added (green) row fills (#2020). They
/// are dark, so their hues sit closer together than the grey tests in
/// [`Theme::ui`] allow and read to them as greys: a `surfaces` theme turned
/// both into its neutral grey, and a high contrast one into its background,
/// which left the diff black and white. The red and the green are what say a
/// line was removed or added, so every dark theme keeps them.
const DIFF_ROW_FILLS: [(u8, u8, u8); 2] = [(0x4a, 0x1f, 0x1f), (0x1f, 0x42, 0x2a)];

/// The light-theme half of [`Theme::ui`]: the dark chrome vocabulary
/// mapped onto VS Code Light Modern.
fn light_ui(dark: Color) -> Color {
    let Color::Rgb(r, g, b) = dark else {
        // The named ANSI colors that read on dark but wash out on white
        // land on their VS Code light-terminal counterparts; everything
        // else (Reset, the legible named colors, indexed) passes through.
        return match dark {
            Color::White => Color::Rgb(0x1f, 0x1f, 0x1f),
            Color::Yellow | Color::LightYellow => Color::Rgb(0x8a, 0x5b, 0x00),
            Color::Green | Color::LightGreen => Color::Rgb(0x10, 0x7c, 0x10),
            Color::Cyan | Color::LightCyan => Color::Rgb(0x05, 0x98, 0xbc),
            Color::Gray => Color::Rgb(0x61, 0x61, 0x61),
            other => other,
        };
    };
    rgb(light_vocab((r, g, b)).unwrap_or_else(|| light_fallback((r, g, b))))
}

/// The recurring dark chrome colors with a hand-picked VS Code Light
/// Modern counterpart; `None` for any other color.
fn light_vocab((r, g, b): (u8, u8, u8)) -> Option<(u8, u8, u8)> {
    Some(match (r, g, b) {
        // -- fills -----------------------------------------------------
        // Popup / widget body -> quickInput.background.
        (0x16, 0x18, 0x1f) => (0xf8, 0xf8, 0xf8),
        (0x1e, 0x1e, 0x1e) => (0xf8, 0xf8, 0xf8),
        // Panel and input fills, darkest first.
        (0x14, 0x14, 0x14) => (0xec, 0xec, 0xec),
        (0x1e, 0x21, 0x2a) => (0xf3, 0xf3, 0xf3),
        (0x1f, 0x24, 0x36) => (0xf3, 0xf3, 0xf3),
        (0x20, 0x24, 0x2b) => (0xe8, 0xe8, 0xe8),
        (0x23, 0x27, 0x2f) => (0xec, 0xec, 0xec),
        (0x2a, 0x2f, 0x3e) => (0xec, 0xec, 0xec),
        (0x2b, 0x31, 0x42) => (0xe0, 0xe0, 0xe0),
        (0x2c, 0x31, 0x40) => (0xe4, 0xe4, 0xe4),
        (0x2f, 0x35, 0x50) => (0xe4, 0xe4, 0xe4),
        (0x34, 0x50, 0x7f) => (0xd0, 0xd0, 0xd0),
        (0x3a, 0x40, 0x52) => (0xd8, 0xd8, 0xd8),
        // Selected list row -> list.activeSelectionBackground.
        (0x1e, 0x3a, 0x6e) => (0xe8, 0xe8, 0xe8),
        // Editor text selection blues -> editor.selectionBackground.
        (0x26, 0x4f, 0x78) => (0xad, 0xd6, 0xff),
        (0x09, 0x4d, 0x77) => (0xad, 0xd6, 0xff),
        (0x07, 0x33, 0x55) => (0xd0, 0xe6, 0xff),
        (0x37, 0x61, 0x8e) => (0xc8, 0xdf, 0xf5),
        // Separators and borders -> widget.border.
        (0x3b, 0x42, 0x52) => (0xe5, 0xe5, 0xe5),
        (0x60, 0x68, 0x78) => (0xc8, 0xc8, 0xc8),
        // -- foregrounds ----------------------------------------------
        (0xff, 0xff, 0xff) => (0x1f, 0x1f, 0x1f),
        (0xec, 0xef, 0xf4) => (0x3b, 0x3b, 0x3b),
        (0xe8, 0xee, 0xf8) => (0x3b, 0x3b, 0x3b),
        (0xe5, 0xe9, 0xf0) => (0x3b, 0x3b, 0x3b),
        (0xcc, 0xcc, 0xcc) => (0x3b, 0x3b, 0x3b),
        (0xd8, 0xde, 0xe9) => (0x42, 0x42, 0x42),
        (0xc5, 0xcd, 0xd9) => (0x50, 0x50, 0x50),
        (0xb4, 0xbe, 0xc8) => (0x50, 0x50, 0x50),
        (0xb0, 0xb8, 0xc8) => (0x50, 0x50, 0x50),
        (0x9d, 0xa5, 0xb4) => (0x61, 0x61, 0x61),
        (0x9a, 0xa4, 0xb2) => (0x61, 0x61, 0x61),
        (0x8e, 0x95, 0xa4) => (0x71, 0x71, 0x71),
        (0x8b, 0x93, 0xa1) => (0x71, 0x71, 0x71),
        (0x7a, 0x82, 0x90) => (0x71, 0x71, 0x71),
        (0xa0, 0xb4, 0xd8) => (0x71, 0x71, 0x71),
        (0x80, 0x88, 0x98) => (0x8e, 0x8e, 0x8e),
        (0x6c, 0x76, 0x86) => (0x8e, 0x8e, 0x8e),
        (0x6c, 0x7d, 0x9c) => (0x8e, 0x8e, 0x8e),
        // Accents: the two recurring blues -> focusBorder.
        (0x4e, 0x9a, 0xff) => (0x00, 0x5f, 0xb8),
        (0x88, 0xc0, 0xd0) => (0x00, 0x5f, 0xb8),
        // -- status hues (dark-tuned pastels -> saturated-on-white) ----
        (0xe5, 0xc0, 0x7b) => (0x8a, 0x5b, 0x00),
        (0xeb, 0xcb, 0x8b) => (0x8a, 0x5b, 0x00),
        (0xcc, 0xa7, 0x00) => (0x8a, 0x5b, 0x00),
        (0xff, 0xa5, 0x00) => (0xc0, 0x6c, 0x00),
        (0xff, 0x9d, 0x2f) => (0xc0, 0x6c, 0x00),
        (0xe0, 0x9a, 0x4e) => (0xc0, 0x6c, 0x00),
        (0xa3, 0xbe, 0x8c) => (0x10, 0x7c, 0x10),
        (0xb6, 0xee, 0xc4) => (0x10, 0x7c, 0x10),
        (0x8c, 0xc2, 0x65) => (0x10, 0x7c, 0x10),
        (0xe7, 0x70, 0x70) => (0xc4, 0x2b, 0x1f),
        (0xf1, 0x4c, 0x4c) => (0xcd, 0x31, 0x31),
        // The sponsor heart's GitHub Sponsors pinks -> GitHub's light ones.
        // The luminance flip would land both on one dull plum, losing hover.
        (0xdb, 0x61, 0xa2) => (0xbf, 0x39, 0x89),
        (0xf7, 0x78, 0xba) => (0x99, 0x28, 0x6e),
        // Fills that carry BLACK text (the editor block cursor, search-match
        // bands, quick-select badges): they must stay light enough for black
        // glyphs to keep >= 4.5:1 contrast, not be darkened as foregrounds.
        (0xae, 0xc6, 0xff) => (0xad, 0xd6, 0xff),
        (0xff, 0x8c, 0x2a) => (0xff, 0x8c, 0x2a),
        (0xff, 0xd7, 0x4a) => (0xbf, 0x88, 0x03),
        _ => return None,
    })
}

impl Theme {
    /// The 16 ANSI terminal colors (black..bright white) the theme's panes
    /// render Named/Indexed 0-15 cell colors with.
    pub fn ansi(self) -> [(u8, u8, u8); 16] {
        self.ansi
    }

    /// The code-highlight palette. The app pushes this into the highlighter
    /// (`highlight::set_syntax_palette`) on every theme switch so tree-sitter
    /// and semantic-token colors follow the active theme.
    pub fn syntax(self) -> SyntaxPalette {
        self.syntax
    }

    /// Primary accent (selected-row text, active chrome).
    pub fn accent(self) -> Color {
        rgb(self.accent)
    }

    /// Primary accent as raw sRGB bytes, baked into the activity-bar change
    /// badge's inline-image canvas (VS Code `activityBarBadge.background`).
    pub fn accent_rgb(self) -> (u8, u8, u8) {
        self.accent
    }

    /// The text color that keeps contrast ON an accent-filled cell (the
    /// hex/sheet/archive cursors paint their glyph over `accent()`). Every
    /// built-in dark theme has a light accent, so black text is unchanged
    /// there; a dark accent (Croft Light's #005fb8) flips to white.
    pub fn accent_contrast_fg(self) -> Color {
        if contrast_ratio((0xff, 0xff, 0xff), self.accent) >= contrast_ratio((0, 0, 0), self.accent)
        {
            Color::White
        } else {
            Color::Black
        }
    }

    /// Selected-row fill in lists/popups.
    pub fn selection(self) -> Color {
        rgb(self.selection)
    }

    /// Soft translucent accent fill behind an active toolbar control (VS Code's
    /// lit-filter highlight): the theme accent blended over the panel
    /// background so a non-default filter/toggle reads as lit without a heavy
    /// opaque box.
    pub fn accent_chip_bg(self) -> Color {
        self.blend_over_bg(self.accent, 0.18)
    }

    /// Filter/search input fill.
    pub fn search_bg(self) -> Color {
        rgb(self.search)
    }

    /// Primary-button / lit-toggle fill.
    pub fn button(self) -> Color {
        rgb(self.button)
    }

    /// On-screen-keyboard normal key cap fill.
    pub fn osk_key_bg(self) -> Color {
        rgb(self.osk_key)
    }

    /// On-screen-keyboard special key cap fill.
    pub fn osk_special_bg(self) -> Color {
        rgb(self.osk_special)
    }

    /// On-screen-keyboard armed (held) key fill.
    pub fn osk_armed_bg(self) -> Color {
        rgb(self.osk_armed)
    }

    /// The editor/panel background as raw sRGB bytes. Used both as the
    /// `SetColors` session fill and as the alpha-blend / canvas-fill target
    /// behind the baked OSC-1337 images so they merge seamlessly.
    pub fn editor_bg_rgb(self) -> (u8, u8, u8) {
        self.bg
    }

    /// The editor/panel background as a ratatui color.
    pub fn editor_bg(self) -> Color {
        rgb(self.bg)
    }

    /// The selection-highlight background as raw sRGB bytes (minimap selection
    /// band).
    pub fn selection_rgb(self) -> (u8, u8, u8) {
        self.selection
    }

    /// Alpha-composite `fg` over this theme's background at `alpha` (0.0..=1.0),
    /// returning an opaque color. Terminal cells can't render real
    /// transparency, so we pre-blend against the known per-theme background —
    /// the trick that reproduces VS Code's translucent scrollbar slider.
    fn blend_over_bg(self, fg: (u8, u8, u8), alpha: f32) -> Color {
        let (br, bgc, bb) = self.bg;
        let mix = |f: u8, b: u8| (f as f32 * alpha + b as f32 * (1.0 - alpha)).round() as u8;
        Color::Rgb(mix(fg.0, br), mix(fg.1, bgc), mix(fg.2, bb))
    }

    /// Background box under a matched bracket pair. VS Code paints
    /// `editorBracketMatch.border` (a subtle outline) which a terminal cell
    /// can't carry, so a faint grey fill blended over each theme's background
    /// stands in, staying legible on both dark themes.
    pub fn bracket_match_bg(self) -> Color {
        self.blend_over_bg((0x9a, 0x9a, 0x9a), 0.35)
    }

    /// Depth-cycled foregrounds for bracket-pair colorization (VS Code
    /// `editorBracketHighlight.foreground1..3`). The dark defaults are VS
    /// Code's gold / orchid / blue; a light-background theme gets VS Code
    /// Light's blue / green / brown, picked by the background's luminance so
    /// manifest themes inherit a legible set either way.
    pub fn bracket_pair_color(self, depth: usize) -> Color {
        let cycle: [(u8, u8, u8); 3] = if self.is_light() {
            [(0x04, 0x31, 0xfa), (0x31, 0x93, 0x31), (0x7b, 0x38, 0x14)]
        } else {
            [(0xff, 0xd7, 0x00), (0xda, 0x70, 0xd6), (0x17, 0x9f, 0xff)]
        };
        let (cr, cg, cb) = cycle[depth % cycle.len()];
        Color::Rgb(cr, cg, cb)
    }

    /// Foreground of an unmatched closing bracket (VS Code
    /// `editorBracketHighlight.unexpectedBracket.foreground`).
    pub fn bracket_unexpected_fg(self) -> Color {
        Color::Rgb(0xff, 0x12, 0x12)
    }

    /// Foreground of rendered whitespace glyphs (VS Code
    /// `editorWhitespace.foreground`): dimmer than the indent guides so an
    /// "all" render stays readable, blended over each theme's background.
    pub fn whitespace_fg(self) -> Color {
        self.blend_over_bg((0x96, 0x96, 0x96), 0.30)
    }

    /// Foreground of an indentation guide (VS Code
    /// `editorIndentGuide.background1`, #404040 on the dark default): a grey
    /// blended over each theme's background so it stays a whisper above the
    /// editor surface on dark and light themes alike.
    pub fn indent_guide(self) -> Color {
        // A `surfaces` theme draws structure in its seam tone, so guides
        // read as the same hairlines that part its panes.
        if let Some(t) = tones(self) {
            return t.hairline();
        }
        self.blend_over_bg((0x88, 0x88, 0x88), 0.38)
    }

    /// An editor ruler's line (#1524; VS Code `editorRuler.foreground`,
    /// #5A5A5A on the dark default): the indent guides' grey, a step
    /// stronger so a ruler reads as a limit rather than structure.
    pub fn ruler(self) -> Color {
        self.blend_over_bg((0x88, 0x88, 0x88), 0.57)
    }

    /// Foreground of the active indentation guide — the guide of the block
    /// containing the cursor (VS Code `editorIndentGuide.activeBackground1`,
    /// #707070 on the dark default). Same grey, blended stronger.
    pub fn indent_guide_active(self) -> Color {
        // One ink step above the hairline the other guides wear.
        if let Some(t) = tones(self) {
            return t.faint();
        }
        self.blend_over_bg((0x88, 0x88, 0x88), 0.80)
    }

    /// The line numbers away from the caret, and the expanded fold chevron
    /// beside them (VS Code `editorLineNumber.foreground`). The terminal's
    /// own dark grey on a boxed theme; the faint ink on a `surfaces` theme,
    /// so the gutter follows the theme's palette instead of the host's.
    pub fn line_number_fg(self) -> Color {
        match tones(self) {
            Some(t) => t.faint(),
            None => Color::DarkGray,
        }
    }

    /// The line number of a caret's line (VS Code
    /// `editorLineNumber.activeForeground`, #C6C6C6 on dark and #0B216F on
    /// light), brighter than the other numbers' grey (#1576). A `surfaces`
    /// theme uses its body text ink, so the caret's number sits in the same
    /// grey family as the rest of the chrome.
    pub fn line_number_active(self) -> Color {
        if let Some(t) = tones(self) {
            t.text()
        } else if self.is_light() {
            Color::Rgb(0x0b, 0x21, 0x6f)
        } else {
            Color::Rgb(0xc6, 0xc6, 0xc6)
        }
    }

    /// Background wash behind the cursor's line (VS Code
    /// `editor.lineHighlightBackground`): the accent at a whisper (8%) over
    /// the editor surface, spanning gutter through code (#248). On a pure
    /// black canvas that whisper is invisible, so a `surfaces` theme lifts
    /// the line to its chrome tone instead: a neutral band in the side bar's
    /// own surface, clearly apart from the raised sticky headers and the
    /// teal selection.
    pub fn current_line_bg(self) -> Color {
        if let Some(t) = tones(self) {
            return t.chrome();
        }
        self.blend_over_bg(self.accent, 0.08)
    }

    /// Background tint under read occurrences of the symbol at the caret
    /// (VS Code `editor.wordHighlightBackground`, #575757 at 72% alpha on
    /// dark; a 25% wash on light so black text stays legible, matching VS
    /// Code Light's #57575740), blended over each theme's background.
    pub fn occurrence_bg(self) -> Color {
        let alpha = if self.is_light() { 0.25 } else { 0.72 };
        self.blend_over_bg((0x57, 0x57, 0x57), alpha)
    }

    /// Background tint under write occurrences of the symbol at the caret
    /// (VS Code `editor.wordHighlightStrongBackground`, #004972 at 72% on
    /// dark, a 25% wash on light): the assignment site reads stronger than
    /// the uses.
    pub fn occurrence_write_bg(self) -> Color {
        let alpha = if self.is_light() { 0.25 } else { 0.72 };
        self.blend_over_bg((0x00, 0x49, 0x72), alpha)
    }

    /// Background of the pinned sticky-scroll header rows (VS Code
    /// `editorStickyScroll.background`): the editor background lifted a hair
    /// so the pinned scope headers read as a distinct band above the content
    /// (toward white on dark themes, toward black on light ones). A
    /// `surfaces` theme floats them on its raised tone, a step above the
    /// chrome-toned current line, so the two bands never read as one.
    pub fn sticky_scroll_bg(self) -> Color {
        if let Some(t) = tones(self) {
            return t.raised();
        }
        let lift = if self.is_light() {
            (0x00, 0x00, 0x00)
        } else {
            (0xff, 0xff, 0xff)
        };
        self.blend_over_bg(lift, 0.06)
    }

    /// Git gutter bar for an added line (VS Code `editorGutter.addedBackground`,
    /// a vivid green). The add/modify/delete decorations are semantic status
    /// colours, identical across both dark themes and legible on either
    /// background, so they are fixed here rather than carried per-theme.
    pub fn git_added(self) -> Color {
        Color::Rgb(0x2e, 0xa0, 0x43)
    }

    /// Git gutter bar for a modified line (VS Code `editorGutter.modifiedBackground`).
    pub fn git_modified(self) -> Color {
        Color::Rgb(0x0c, 0x7d, 0xc4)
    }

    /// Git gutter bar marking a deletion (VS Code `editorGutter.deletedBackground`).
    pub fn git_deleted(self) -> Color {
        Color::Rgb(0xf8, 0x51, 0x49)
    }

    /// The deletion/failure red as raw sRGB bytes, baked into the Testing
    /// failing-count badge canvas. Same value as [`Theme::git_deleted`].
    pub fn git_deleted_rgb(self) -> (u8, u8, u8) {
        (0xf8, 0x51, 0x49)
    }

    /// Explorer name and badge colour for a changed path (#1513): VS Code's
    /// `gitDecoration.*ResourceForeground` defaults, the dark-theme set on
    /// dark backgrounds and the light-theme set on light ones.
    pub fn git_decoration_fg(self, dec: crate::git::GitDecoration) -> Color {
        use crate::git::GitDecoration as D;
        let (r, g, b) = if self.is_light() {
            match dec {
                D::Modified => (0x89, 0x55, 0x03),
                D::Untracked | D::Renamed => (0x00, 0x71, 0x00),
                D::Added => (0x58, 0x7c, 0x0c),
                D::Deleted | D::Conflicted => (0xad, 0x07, 0x07),
            }
        } else {
            match dec {
                D::Modified => (0xe2, 0xc0, 0x8d),
                D::Untracked | D::Renamed => (0x73, 0xc9, 0x91),
                D::Added => (0x81, 0xb8, 0x8b),
                D::Deleted => (0xc7, 0x4e, 0x39),
                D::Conflicted => (0xe4, 0x67, 0x6b),
            }
        };
        Color::Rgb(r, g, b)
    }

    /// Explorer name foreground for a git-ignored file or directory (VS Code
    /// `gitDecoration.ignoredResourceForeground`, #8C8C8C on dark themes).
    /// White at 55% over the theme background lands exactly on that grey for
    /// the Black theme and stays a legible muted grey on every dark bg; a
    /// light background blends toward black instead, landing on the same
    /// #8C8C8C for pure white rather than vanishing into it.
    pub fn ignored_fg(self) -> Color {
        if self.is_light() {
            self.blend_over_bg((0x00, 0x00, 0x00), 0.45)
        } else {
            self.blend_over_bg((0xff, 0xff, 0xff), 0.55)
        }
    }

    /// The scrollbar track. VS Code paints no track, so we match the editor
    /// background and the lane melts away on every theme.
    pub fn scrollbar_track(self) -> Color {
        self.editor_bg()
    }

    /// The scrollbar thumb when its pane is unfocused (VS Code's resting
    /// `scrollbarSlider.background`, #797979 at 40% alpha).
    pub fn scrollbar_thumb(self) -> Color {
        // A `surfaces` theme rests the thumb in its seam tone: present, cool
        // and quiet, the same hairline that parts its panes.
        if let Some(t) = tones(self) {
            return t.hairline();
        }
        self.blend_over_bg((0x79, 0x79, 0x79), 0.40)
    }

    /// The scrollbar thumb when its pane is focused (VS Code's brighter hover
    /// value, #646464 at 70% alpha). On a `surfaces` theme, the hairline a
    /// quarter of the way to the muted ink: brighter, still the cool grey.
    pub fn scrollbar_thumb_focused(self) -> Color {
        if let Some(t) = tones(self) {
            return rgb(blend(t.muted, 0.25, t.hairline));
        }
        self.blend_over_bg((0x64, 0x64, 0x64), 0.70)
    }

    /// A secondary caret's block (multi-cursor): VS Code's periwinkle on a
    /// boxed theme; the accent on a `surfaces` theme, where every caret is
    /// the one colour that means "you are typing here".
    pub fn secondary_caret_bg(self) -> Color {
        match tones(self) {
            Some(t) => t.accent(),
            None => self.ui(Color::Rgb(0xae, 0xc6, 0xff)),
        }
    }

    /// The editor tab bar's background (VS Code
    /// `editorGroupHeader.tabsBackground`), including the gap right of the
    /// last tab.
    pub fn tab_strip_bg(self) -> Color {
        rgb(self.tab_strip)
    }

    /// An inactive tab's body fill.
    pub fn tab_inactive_bg(self) -> Color {
        rgb(self.tab_inactive)
    }

    /// The active tab's body fill.
    pub fn tab_active_bg(self) -> Color {
        rgb(self.tab_active)
    }

    /// An inactive tab's body while the pointer rests on it (VS Code
    /// `tab.hoverBackground`); the active tab is already prominent and never
    /// lifts.
    pub fn tab_hover_bg(self) -> Color {
        rgb(self.tab_hover)
    }

    /// The pill behind the close cross / pin glyph while the pointer is on
    /// that cell (VS Code `toolbar.hoverBackground`). Must stay distinct from
    /// [`Theme::tab_active_bg`] or the hover is invisible on the active tab.
    pub fn tab_close_pill_bg(self) -> Color {
        rgb(self.tab_pill)
    }

    /// [`Theme::ui`] over raw sRGB bytes, for the inline-image bakes that
    /// composite pixels instead of styling cells.
    fn ui_rgb(self, dark: (u8, u8, u8)) -> (u8, u8, u8) {
        match self.ui(rgb(dark)) {
            Color::Rgb(r, g, b) => (r, g, b),
            _ => dark,
        }
    }

    /// Resting ink of an unselected activity-bar icon (VS Code
    /// `activityBar.inactiveForeground`, #616161 on Light Modern).
    ///
    /// Croft Loch rests its icons in the muted ink, so the column recedes
    /// behind the side bar's labels instead of competing with them.
    pub fn activity_icon_inactive_rgb(self) -> (u8, u8, u8) {
        if let Some(t) = tones(self) {
            return t.muted;
        }
        self.ui_rgb((0x9d, 0xa5, 0xb4))
    }

    /// Ink of the selected activity-bar icon, and of any icon under the
    /// pointer (VS Code `activityBar.foreground`, #1f1f1f on Light Modern).
    /// The dark chrome paints these white, which is exactly why the baked
    /// icons cannot keep a hardcoded tint: on a light bar white ink is
    /// invisible (issue #225).
    ///
    /// Croft Loch's is the strong ink: the region's one emphasised mark.
    pub fn activity_icon_active_rgb(self) -> (u8, u8, u8) {
        if let Some(t) = tones(self) {
            return t.strong;
        }
        self.ui_rgb((0xff, 0xff, 0xff))
    }

    /// Ink of an unselected icon under the pointer. Croft Loch lifts it to
    /// body text, a step short of the selected icon's strong ink, so hover
    /// and selection differ by more than the pill; every other theme lifts
    /// it all the way to the active ink, as VS Code does.
    pub fn activity_icon_hover_rgb(self) -> (u8, u8, u8) {
        match tones(self) {
            Some(t) => t.text,
            None => self.activity_icon_active_rgb(),
        }
    }

    /// The selection bar down the left edge of the selected icon (VS Code
    /// `activityBar.activeBorder`, #005fb8 on Light Modern).
    pub fn activity_icon_pill_rgb(self) -> (u8, u8, u8) {
        self.ui_rgb((0x4e, 0x9a, 0xff))
    }

    /// [`Theme::activity_icon_inactive_rgb`] as a cell color, for the glyph
    /// fallback the image-less terminals render. Both paths draw the same
    /// bar, so they read their ink from the same place.
    pub fn activity_icon_inactive(self) -> Color {
        rgb(self.activity_icon_inactive_rgb())
    }

    /// [`Theme::activity_icon_active_rgb`] as a cell color.
    pub fn activity_icon_active(self) -> Color {
        rgb(self.activity_icon_active_rgb())
    }

    /// [`Theme::activity_icon_hover_rgb`] as a cell color.
    pub fn activity_icon_hover(self) -> Color {
        rgb(self.activity_icon_hover_rgb())
    }

    /// [`Theme::activity_icon_pill_rgb`] as a cell color.
    pub fn activity_icon_pill(self) -> Color {
        rgb(self.activity_icon_pill_rgb())
    }

    /// Resting ink of the activity bar's sponsor heart (#1940): GitHub
    /// Sponsors' pink (`fgColor.sponsors`), the one icon on the bar that is
    /// not grey, as on GitHub's own Sponsor button. Croft Loch rests it in
    /// the muted ink like its neighbours and lets the pink bloom only under
    /// the pointer, so the bar's loudest pixel is not an idle heart.
    pub fn activity_sponsor_rgb(self) -> (u8, u8, u8) {
        if let Some(t) = tones(self) {
            return t.muted;
        }
        self.ui_rgb((0xdb, 0x61, 0xa2))
    }

    /// The sponsor heart under the pointer: the next step along GitHub's
    /// pink scale, lighter on a dark bar and darker on a light one.
    pub fn activity_sponsor_hover_rgb(self) -> (u8, u8, u8) {
        self.ui_rgb((0xf7, 0x78, 0xba))
    }

    /// [`Theme::activity_sponsor_rgb`] as a cell color.
    pub fn activity_sponsor(self) -> Color {
        rgb(self.activity_sponsor_rgb())
    }

    /// [`Theme::activity_sponsor_hover_rgb`] as a cell color.
    pub fn activity_sponsor_hover(self) -> Color {
        rgb(self.activity_sponsor_hover_rgb())
    }
}

impl Default for Theme {
    fn default() -> Self {
        Theme::LOCH
    }
}

fn rgb(c: (u8, u8, u8)) -> Color {
    Color::Rgb(c.0, c.1, c.2)
}

/// The RGB of a named ANSI color, as VS Code's dark terminal paints it,
/// for adapters that need a value to adjust.
fn named_rgb(c: Color) -> Option<(u8, u8, u8)> {
    let i = match c {
        Color::Red => 1,
        Color::Green => 2,
        Color::Yellow => 3,
        Color::Blue => 4,
        Color::Magenta => 5,
        Color::Cyan => 6,
        Color::LightRed => 9,
        Color::LightGreen => 10,
        Color::LightYellow => 11,
        Color::LightBlue => 12,
        Color::LightMagenta => 13,
        Color::LightCyan => 14,
        _ => return None,
    };
    Some(VSCODE_ANSI[i])
}

/// WCAG 2 relative luminance of an sRGB color (0.0 black ..= 1.0 white).
fn relative_luminance((r, g, b): (u8, u8, u8)) -> f64 {
    let lin = |v: u8| {
        let s = f64::from(v) / 255.0;
        if s <= 0.039_28 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
}

/// WCAG 2 contrast ratio between two colors (1.0 ..= 21.0).
pub fn contrast_ratio(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// Blend `c` toward `toward` in small steps until it reads at `ratio`
/// against `bg`, keeping as much of its hue as that allows.
fn raise_contrast(
    c: (u8, u8, u8),
    bg: (u8, u8, u8),
    toward: (u8, u8, u8),
    ratio: f64,
) -> (u8, u8, u8) {
    let mut out = c;
    let mut step: f32 = 0.0;
    while contrast_ratio(out, bg) < ratio && step < 1.0 {
        step += 0.05;
        out = blend(toward, step.min(1.0), c);
    }
    out
}

/// Perceived luminance (0..=255) of an sRGB tuple.
fn luma((r, g, b): (u8, u8, u8)) -> f32 {
    0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)
}

/// The [`Theme::ui`] fallback for colors outside the mapped vocabulary: a
/// light foreground scales toward black (keeping hue) until it reads on
/// white; a dark fill blends to near-white with a whisper of its hue left.
fn light_fallback(c: (u8, u8, u8)) -> (u8, u8, u8) {
    let l = luma(c);
    if l >= 128.0 {
        let k = 80.0 / l;
        let scale = |v: u8| (f32::from(v) * k).round().min(255.0) as u8;
        (scale(c.0), scale(c.1), scale(c.2))
    } else {
        blend(c, 0.12, (0xf5, 0xf5, 0xf5))
    }
}

/// Alpha-composite `fg` over `bg` at `alpha`, as raw bytes. The tuple-level
/// sibling of [`Theme::blend_over_bg`], for derivations at parse time.
fn blend(fg: (u8, u8, u8), alpha: f32, bg: (u8, u8, u8)) -> (u8, u8, u8) {
    let mix = |f: u8, b: u8| (f as f32 * alpha + b as f32 * (1.0 - alpha)).round() as u8;
    (mix(fg.0, bg.0), mix(fg.1, bg.1), mix(fg.2, bg.2))
}

/// Parse `#rrggbb` (case-insensitive); anything malformed degrades to black so
/// a typo'd theme manifest can't crash croft.
fn parse_hex(s: &str) -> (u8, u8, u8) {
    let h = s.strip_prefix('#').unwrap_or(s);
    if h.len() == 6
        && h.is_ascii()
        && let (Ok(r), Ok(g), Ok(b)) = (
            u8::from_str_radix(&h[0..2], 16),
            u8::from_str_radix(&h[2..4], 16),
            u8::from_str_radix(&h[4..6], 16),
        )
    {
        return (r, g, b);
    }
    (0, 0, 0)
}

/// A grey at `c`'s lightness with the cool, faintly teal cast of Croft
/// Loch's surfaces instead of croft's legacy navy one. The cast fades out
/// toward black so the darkest fills stay neutral.
fn cool_grey(c: (u8, u8, u8)) -> (u8, u8, u8) {
    let l = luma(c);
    let k = (l / 48.0).min(1.0);
    let ch = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    (ch(l - 3.0 * k), ch(l + k), ch(l + 2.0 * k))
}

/// A `surfaces` theme's tones, each omitted one derived from its background:
/// chrome and raised step away from it the way VS Code 2026's side bar and
/// widgets step away from its editor, the hairline a step further, and muted
/// text halfway to the opposite extreme.
fn surfaces_from_decl(d: &crate::lsp::manifest::ThemeDecl) -> Surfaces {
    let bg = parse_hex(&d.background);
    let lift = if luma(bg) > 128.0 {
        (0x00, 0x00, 0x00)
    } else {
        (0xff, 0xff, 0xff)
    };
    Surfaces {
        chrome: hex_or(&d.chrome, blend(lift, 0.05, bg)),
        raised: hex_or(&d.raised, blend(lift, 0.08, bg)),
        hairline: hex_or(&d.hairline, blend(lift, 0.14, bg)),
        muted: hex_or(&d.fg_muted, blend(lift, 0.5, bg)),
    }
}

/// An `ambient_glow` theme's corner glow peaks, defaulting any omitted corner
/// to Croft's presentation teal and warm amber ([`AmbientGlow::DEFAULT`]).
fn ambient_glow_from_decl(d: &crate::lsp::manifest::ThemeDecl) -> AmbientGlow {
    AmbientGlow {
        top_left: hex_or(&d.glow_top_left, AmbientGlow::DEFAULT.top_left),
        bottom_right: hex_or(&d.glow_bottom_right, AmbientGlow::DEFAULT.bottom_right),
    }
}

/// Parse an optional `#rrggbb`, falling back to `default` when the string is
/// empty (the field was omitted in the manifest) — lets a theme override only
/// the syntax colors it cares about and inherit Base16 for the rest.
fn hex_or(s: &str, default: (u8, u8, u8)) -> (u8, u8, u8) {
    if s.is_empty() { default } else { parse_hex(s) }
}

/// Leak a manifest string to `&'static` (bounded by the installed theme count,
/// loaded once). Same rationale as the LSP manifest interner.
fn intern(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_blue_keeps_the_historical_background() {
        assert_eq!(Theme::DARK_BLUE.editor_bg_rgb(), (0x1e, 0x22, 0x2e));
    }

    #[test]
    fn black_is_true_black() {
        assert_eq!(Theme::BLACK.editor_bg_rgb(), (0x00, 0x00, 0x00));
    }

    #[test]
    fn parse_hex_reads_rrggbb_and_degrades_to_black() {
        assert_eq!(parse_hex("#1e222e"), (0x1e, 0x22, 0x2e));
        assert_eq!(parse_hex("000000"), (0, 0, 0));
        assert_eq!(parse_hex("nonsense"), (0, 0, 0));
        // Six UTF-8 bytes whose byte offset 2 falls mid-character must degrade
        // safely instead of panicking on slice indexing.
        assert_eq!(parse_hex("a€ab"), (0, 0, 0));
        assert_eq!(parse_hex("#a€ab"), (0, 0, 0));
    }

    #[test]
    fn bundled_manifest_themes_match_the_const_palettes() {
        // The data move must be byte-for-byte: the baked-in manifest reproduces
        // the historical const palettes exactly.
        assert_eq!(
            Theme::from_id("black"),
            Theme::BLACK,
            "manifest == const BLACK"
        );
        assert_eq!(
            Theme::from_id("dark-blue"),
            Theme::DARK_BLUE,
            "manifest == const DARK_BLUE"
        );
        assert_eq!(
            Theme::from_id("loch"),
            Theme::LOCH,
            "manifest == const LOCH"
        );
        assert_eq!(
            Theme::from_id("present"),
            Theme::PRESENT,
            "manifest == const PRESENT"
        );
    }

    #[test]
    fn built_in_tab_chrome_is_byte_identical_to_the_legacy_constants() {
        // The tab strip's colors were hardcoded constants in
        // src/widgets/editor.rs before they became theme data; the two
        // built-ins must keep rendering exactly as before the move.
        let b = Theme::BLACK;
        assert_eq!(b.tab_strip_bg(), Color::Rgb(0x1f, 0x24, 0x36));
        assert_eq!(b.tab_inactive_bg(), Color::Rgb(0x2a, 0x2f, 0x3e));
        assert_eq!(b.tab_active_bg(), Color::Rgb(0x26, 0x4f, 0x4a));
        assert_eq!(b.tab_hover_bg(), Color::Rgb(0x2f, 0x35, 0x50));
        assert_eq!(b.tab_close_pill_bg(), Color::Rgb(0x3c, 0x8a, 0x7e));
        let d = Theme::DARK_BLUE;
        assert_eq!(d.tab_strip_bg(), Color::Rgb(0x1f, 0x24, 0x36));
        assert_eq!(d.tab_inactive_bg(), Color::Rgb(0x2a, 0x2f, 0x3e));
        assert_eq!(d.tab_active_bg(), Color::Rgb(0x1e, 0x3a, 0x6e));
        assert_eq!(d.tab_hover_bg(), Color::Rgb(0x34, 0x50, 0x7f));
        assert_eq!(d.tab_close_pill_bg(), Color::Rgb(0x4e, 0x9a, 0xff));
    }

    #[test]
    fn manifest_themes_without_tab_colors_derive_them_from_the_palette() {
        // A theme that declares no tab_* fields still gets full tab chrome:
        // strip from its secondary panel fill, active tab from its selection,
        // close pill from its accent. No theme can fall back to another
        // theme's (navy) chrome.
        let s = Theme::from_id("solarized-dark");
        assert_eq!(s.id(), "solarized-dark");
        assert_eq!(s.tab_strip_bg(), s.search_bg());
        assert_eq!(s.tab_active_bg(), s.selection());
        assert_eq!(s.tab_close_pill_bg(), s.accent());
        assert_ne!(
            s.tab_strip_bg(),
            Theme::DARK_BLUE.tab_strip_bg(),
            "solarized must not wear the built-ins' navy strip"
        );
    }

    #[test]
    fn registry_lists_both_first_party_themes() {
        let ids: Vec<&str> = Theme::all().iter().map(|t| t.id()).collect();
        assert!(ids.contains(&"black"));
        assert!(ids.contains(&"dark-blue"));
    }

    #[test]
    fn editor_inspired_themes_all_load() {
        // Every bundled [[themes]] block must parse (a bad hex or missing field
        // silently drops the theme via `.ok()`), so pin the full roster.
        let ids: Vec<&str> = Theme::all().iter().map(|t| t.id()).collect();
        for id in [
            "one-dark-pro",
            "dracula",
            "monokai",
            "nord",
            "gruvbox-dark",
            "tokyo-night",
            "catppuccin-mocha",
            "solarized-dark",
            "github-dark",
            "darcula",
        ] {
            assert!(ids.contains(&id), "theme `{id}` missing from registry");
        }
        // These are imports of external editor palettes, not croft's own brand:
        // they must use the flat-accent look, never the teal gradient chrome.
        // Croft Black, Croft Loch, and Croft Present are the brand.
        for t in Theme::all() {
            if !matches!(t.id(), "black" | "loch" | "present") {
                assert!(!t.gradient(), "`{}` must not use gradient chrome", t.id());
            }
        }
    }

    #[test]
    fn imported_themes_carry_their_own_syntax_palette() {
        // The whole point of the fix: switching theme must recolor code. Pin a
        // couple of signature token colors so a regression to Base16 is caught.
        let one_dark = Theme::from_id("one-dark-pro");
        assert_eq!(one_dark.syntax().keyword, (0xc6, 0x78, 0xdd)); // purple
        assert_ne!(one_dark.syntax(), SyntaxPalette::BASE16);

        let dracula = Theme::from_id("dracula");
        assert_eq!(dracula.syntax().string, (0xf1, 0xfa, 0x8c)); // yellow
        assert_ne!(dracula.syntax().keyword, one_dark.syntax().keyword);

        // Built-ins keep the historical Base16 code colors (no regression).
        assert_eq!(Theme::BLACK.syntax(), SyntaxPalette::BASE16);
        assert_eq!(Theme::DARK_BLUE.syntax(), SyntaxPalette::BASE16);
    }

    #[test]
    fn imported_themes_carry_their_own_ansi_terminal_palette() {
        // The terminal palette must follow the theme too, not fall back to the
        // shared VS Code default. Pin a couple of signature ANSI slots.
        let dracula = Theme::from_id("dracula").ansi();
        assert_eq!(dracula[5], (0xff, 0x79, 0xc6)); // magenta = Dracula pink
        assert_ne!(dracula, VSCODE_ANSI);

        let gruvbox = Theme::from_id("gruvbox-dark").ansi();
        assert_eq!(gruvbox[1], (0xcc, 0x24, 0x1d)); // red
        assert_ne!(gruvbox, dracula);

        // Built-ins keep the VS Code default ANSI (no regression).
        assert_eq!(Theme::BLACK.ansi(), VSCODE_ANSI);
    }

    #[test]
    fn omitted_syntax_fields_fall_back_to_base16() {
        assert_eq!(hex_or("", (1, 2, 3)), (1, 2, 3));
        assert_eq!(hex_or("#0a0b0c", (1, 2, 3)), (0x0a, 0x0b, 0x0c));
    }

    #[test]
    fn id_round_trips_through_from_id() {
        for theme in Theme::all() {
            assert_eq!(Theme::from_id(theme.id()), *theme);
        }
    }

    #[test]
    fn unknown_id_falls_back_to_default() {
        assert_eq!(Theme::from_id("chartreuse"), Theme::default_theme());
    }

    #[test]
    fn default_is_croft_loch() {
        assert_eq!(Theme::default_theme(), Theme::LOCH);
        assert_eq!(Theme::default(), Theme::LOCH);
        // A config that never picked a theme gets it too.
        assert_eq!(Theme::from_id(""), Theme::LOCH);
    }

    #[test]
    fn black_uses_gradient_brand_chrome_dark_blue_does_not() {
        assert!(Theme::BLACK.gradient());
        assert!(!Theme::DARK_BLUE.gradient());
    }

    #[test]
    fn croft_light_ships_the_verified_vscode_light_palette() {
        let l = Theme::from_id("light");
        assert_eq!(l.label(), "Croft Light");
        assert!(l.is_light(), "white background must classify as light");
        assert_eq!(l.editor_bg_rgb(), (0xff, 0xff, 0xff));
        assert_eq!(l.accent_rgb(), (0x00, 0x5f, 0xb8));
        assert!(!l.gradient(), "the teal brand gradient is dark chrome");
        // VS Code Light+ code colors: blue keywords, red strings, green
        // comments, the Light Modern editor foreground.
        assert_eq!(l.syntax().keyword, (0x00, 0x00, 0xff));
        assert_eq!(l.syntax().string, (0xa3, 0x15, 0x15));
        assert_eq!(l.syntax().comment, (0x00, 0x80, 0x00));
        assert_eq!(l.syntax().fg, (0x3b, 0x3b, 0x3b));
        // VS Code's light terminal ANSI palette: the dark green and the
        // grey "white" slots are its signatures.
        assert_eq!(l.ansi()[2], (0x10, 0x7c, 0x10));
        assert_eq!(l.ansi()[7], (0x55, 0x55, 0x55));
        // Tab chrome: the white active tab lifting off the #f8f8f8 strip.
        assert_eq!(l.tab_strip_bg(), Color::Rgb(0xf8, 0xf8, 0xf8));
        assert_eq!(l.tab_active_bg(), Color::Rgb(0xff, 0xff, 0xff));
    }

    #[test]
    fn only_the_light_theme_classifies_as_light() {
        for t in Theme::all() {
            assert_eq!(
                t.is_light(),
                t.id() == "light" || t.id() == "hc-light",
                "`{}` misclassified by is_light",
                t.id()
            );
        }
    }

    #[test]
    fn the_ui_adapter_is_the_identity_on_every_dark_theme() {
        // The whole sweep's safety net: wrapping a hardcoded chrome color in
        // `theme.ui(..)` must be byte-for-byte invisible on dark themes.
        // High contrast themes adapt on purpose (#1548), and so does a
        // `surfaces` theme (Croft Loch).
        for t in Theme::all() {
            if t.is_light() || t.high_contrast() || t.surfaces().is_some() {
                continue;
            }
            for c in [
                Color::Rgb(0x16, 0x18, 0x1f),
                Color::Rgb(0xec, 0xef, 0xf4),
                Color::Rgb(0x12, 0x34, 0x56),
                Color::White,
                Color::Reset,
            ] {
                assert_eq!(t.ui(c), c, "`{}` must pass {c:?} through", t.id());
            }
        }
    }

    #[test]
    fn the_ui_adapter_maps_the_dark_chrome_vocabulary_onto_light() {
        let l = Theme::from_id("light");
        // The recurring popup constants land on their Light Modern versions.
        assert_eq!(
            l.ui(Color::Rgb(0x16, 0x18, 0x1f)),
            Color::Rgb(0xf8, 0xf8, 0xf8),
            "popup fill -> quickInput.background"
        );
        assert_eq!(
            l.ui(Color::Rgb(0xec, 0xef, 0xf4)),
            Color::Rgb(0x3b, 0x3b, 0x3b),
            "primary text -> Light Modern foreground"
        );
        assert_eq!(
            l.ui(Color::Rgb(0x4e, 0x9a, 0xff)),
            Color::Rgb(0x00, 0x5f, 0xb8),
            "accent blue -> focusBorder"
        );
        assert_eq!(
            l.ui(Color::Rgb(0x1e, 0x3a, 0x6e)),
            Color::Rgb(0xe8, 0xe8, 0xe8),
            "selected row -> list.activeSelectionBackground"
        );
        assert_eq!(
            l.ui(Color::White),
            Color::Rgb(0x1f, 0x1f, 0x1f),
            "white popup titles go near-black"
        );
        let luma = |c: Color| {
            let Color::Rgb(r, g, b) = c else {
                panic!("adapter must return Rgb, got {c:?}")
            };
            0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)
        };
        // Unmapped colors still land legibly: a light foreground darkens,
        // a dark fill lightens to near-white.
        assert!(luma(l.ui(Color::Rgb(0xab, 0xcd, 0xef))) < 128.0);
        assert!(luma(l.ui(Color::Rgb(0x10, 0x20, 0x30))) > 200.0);
        // Fills that carry black text (block cursor, active search match)
        // must stay LIGHT rather than be darkened as foregrounds.
        assert!(luma(l.ui(Color::Rgb(0xae, 0xc6, 0xff))) > 150.0);
        assert!(luma(l.ui(Color::Rgb(0xff, 0x8c, 0x2a))) > 150.0);
    }

    /// #248: the current-line wash is the accent at 8% — a whisper on the
    /// Black theme, and near-white on Croft Light so black text keeps its
    /// contrast.
    #[test]
    fn current_line_wash_is_a_whisper_of_the_accent() {
        assert_eq!(Theme::BLACK.current_line_bg(), Color::Rgb(0x06, 0x0e, 0x0d));
        let l = Theme::from_id("light");
        let Color::Rgb(r, g, b) = l.current_line_bg() else {
            panic!("expected Rgb")
        };
        assert!(0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b) > 230.0);
    }

    /// Croft Loch's editor draws from its own tones: a visible chrome band
    /// for the caret's line, apart from the raised sticky headers and the
    /// teal selection; hairline guides and scrollbar thumb with a brighter
    /// step for the active guide and a focused pane; faint line numbers;
    /// and the accent for a secondary caret. Croft Black keeps every value.
    #[test]
    fn croft_loch_editor_washes_come_from_its_tones() {
        let loch = Theme::LOCH;
        let t = tones(loch).expect("Loch has surfaces");
        assert_eq!(loch.current_line_bg(), t.chrome());
        assert_ne!(loch.current_line_bg(), loch.sticky_scroll_bg());
        assert_ne!(
            loch.current_line_bg(),
            loch.ui(Color::Rgb(0x26, 0x4f, 0x78))
        );
        assert_eq!(loch.sticky_scroll_bg(), t.raised());
        assert_eq!(loch.indent_guide(), t.hairline());
        assert_ne!(loch.indent_guide_active(), loch.indent_guide());
        assert_eq!(loch.scrollbar_thumb(), t.hairline());
        let luma = |c: Color| match c {
            Color::Rgb(r, g, b) => u32::from(r) + u32::from(g) + u32::from(b),
            _ => panic!("expected Rgb"),
        };
        assert!(luma(loch.scrollbar_thumb_focused()) > luma(loch.scrollbar_thumb()));
        assert_eq!(loch.line_number_fg(), t.faint());
        assert_eq!(loch.line_number_active(), t.text());
        assert_eq!(loch.secondary_caret_bg(), loch.accent());
        let black = Theme::BLACK;
        assert_eq!(black.line_number_fg(), Color::DarkGray);
        assert_eq!(black.line_number_active(), Color::Rgb(0xc6, 0xc6, 0xc6));
        assert_eq!(black.secondary_caret_bg(), Color::Rgb(0xae, 0xc6, 0xff));
        assert_eq!(black.scrollbar_thumb(), Color::Rgb(0x30, 0x30, 0x30));
        assert_eq!(black.indent_guide(), Color::Rgb(0x34, 0x34, 0x34));
        assert_eq!(black.sticky_scroll_bg(), Color::Rgb(0x0f, 0x0f, 0x0f));
    }

    /// Croft Loch's code palette is its own, tuned for the black canvas,
    /// and every role stays readable there; the boxed built-ins keep
    /// Base16 Ocean byte for byte.
    #[test]
    fn croft_loch_carries_a_code_palette_for_its_black_canvas() {
        let p = Theme::LOCH.syntax();
        assert_eq!(p, SyntaxPalette::LOCH);
        assert_ne!(p, SyntaxPalette::BASE16);
        assert_eq!(
            Theme::from_id("loch").syntax(),
            p,
            "manifest mirrors the const"
        );
        for (role, c) in [
            ("comment", p.comment),
            ("keyword", p.keyword),
            ("string", p.string),
            ("constant", p.constant),
            ("function", p.function),
            ("type", p.type_),
            ("tag", p.tag),
            ("fg", p.fg),
        ] {
            let ratio = contrast_ratio(c, Theme::LOCH.editor_bg_rgb());
            assert!(ratio >= 4.5, "{role} reads at {ratio:.2}:1");
        }
        assert_eq!(Theme::BLACK.syntax(), SyntaxPalette::BASE16);
    }

    #[test]
    fn accent_contrast_fg_flips_only_on_dark_accents() {
        // Built-in dark themes have light accents: black text, unchanged.
        assert_eq!(Theme::BLACK.accent_contrast_fg(), Color::Black);
        assert_eq!(Theme::DARK_BLUE.accent_contrast_fg(), Color::Black);
        // Croft Light's #005fb8 accent is dark: white text keeps contrast.
        assert_eq!(Theme::from_id("light").accent_contrast_fg(), Color::White);
    }

    #[test]
    fn derived_blends_flip_direction_on_the_light_background() {
        let l = Theme::from_id("light");
        let luma = |c: Color| {
            let Color::Rgb(r, g, b) = c else {
                panic!("expected Rgb, got {c:?}")
            };
            0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)
        };
        // The white-blend helpers must darken on white, not brighten into
        // invisibility: ignored files a readable grey, sticky headers a
        // shade below the editor surface, occurrence tints a light wash
        // that keeps black text legible.
        assert!(
            luma(l.ignored_fg()) < 200.0,
            "ignored files must stay visible"
        );
        assert!(luma(l.sticky_scroll_bg()) < 255.0 - 1.0);
        assert!(
            luma(l.occurrence_bg()) > 180.0,
            "occurrence tint must stay a wash"
        );
        // Dark themes keep their historical values.
        assert_eq!(
            Theme::BLACK.ignored_fg(),
            Color::Rgb(0x8c, 0x8c, 0x8c),
            "black ignored grey unchanged"
        );
    }

    /// Issue #225: the activity-bar icons are baked as inline images with a
    /// tint chosen away from the render call site, so the palette has to come
    /// from the theme. On a light bar the dark chrome's white ink would paint
    /// the selected icon invisible.
    #[test]
    fn light_activity_icon_ink_is_vs_code_light_modern() {
        let l = Theme::from_id("light");
        assert_eq!(
            l.activity_icon_active_rgb(),
            (0x1f, 0x1f, 0x1f),
            "selected / hovered icon = activityBar.foreground"
        );
        assert_eq!(
            l.activity_icon_inactive_rgb(),
            (0x61, 0x61, 0x61),
            "resting icon = activityBar.inactiveForeground"
        );
        assert_eq!(
            l.activity_icon_pill_rgb(),
            (0x00, 0x5f, 0xb8),
            "selection bar = activityBar.activeBorder"
        );
        // Every ink must read against the bar it is painted on, and the
        // selected icon must be darker than the resting ones so selection
        // survives without relying on the pill alone.
        let bar = luma(l.editor_bg_rgb());
        for ink in [
            l.activity_icon_active_rgb(),
            l.activity_icon_inactive_rgb(),
            l.activity_icon_pill_rgb(),
        ] {
            assert!(
                bar - luma(ink) > 90.0,
                "{ink:?} must contrast against the light activity bar"
            );
        }
        assert!(
            luma(l.activity_icon_active_rgb()) < luma(l.activity_icon_inactive_rgb()),
            "the selected icon reads stronger than the resting ones"
        );
    }

    #[test]
    fn dark_activity_icon_ink_keeps_the_historical_chrome() {
        for t in Theme::all()
            .iter()
            .filter(|t| !t.is_light() && !t.high_contrast() && t.surfaces().is_none())
        {
            assert_eq!(t.activity_icon_active_rgb(), (0xff, 0xff, 0xff));
            assert_eq!(t.activity_icon_inactive_rgb(), (0x9d, 0xa5, 0xb4));
            assert_eq!(t.activity_icon_pill_rgb(), (0x4e, 0x9a, 0xff));
        }
        // Croft Loch's selection bar is its own teal, not the VS Code blue.
        let loch = Theme::from_id("loch");
        assert_eq!(loch.activity_icon_pill_rgb(), loch.accent_rgb());
    }

    /// Croft Loch's activity bar recedes: icons rest in the muted ink, hover
    /// lifts one to body text, the selected one is the strong ink, and the
    /// sponsor heart rests muted with its pink kept for the pointer. Every
    /// other theme's hover is still its active ink.
    #[test]
    fn croft_loch_activity_icons_rest_muted_and_hover_a_step_below_selected() {
        let loch = Theme::from_id("loch");
        let t = tones(loch).unwrap();
        assert_eq!(loch.activity_icon_inactive_rgb(), t.muted);
        assert_eq!(loch.activity_icon_hover_rgb(), t.text);
        assert_eq!(loch.activity_icon_active_rgb(), t.strong);
        assert_ne!(
            loch.activity_icon_hover_rgb(),
            loch.activity_icon_active_rgb()
        );
        assert_eq!(loch.activity_sponsor_rgb(), t.muted);
        assert_eq!(loch.activity_sponsor_hover_rgb(), (0xf7, 0x78, 0xba));
        for theme in Theme::all().iter().filter(|t| t.surfaces().is_none()) {
            assert_eq!(
                theme.activity_icon_hover_rgb(),
                theme.activity_icon_active_rgb(),
                "{}",
                theme.label()
            );
        }
    }

    /// #1940: the sponsor heart is GitHub Sponsors' pink on a dark bar and
    /// GitHub's light-mode pink on Croft Light. On every theme its hover is a
    /// different ink, so the pointer still shows on it.
    #[test]
    fn the_sponsor_heart_wears_github_sponsors_pink_and_hover_shows() {
        assert_eq!(Theme::BLACK.activity_sponsor_rgb(), (0xdb, 0x61, 0xa2));
        assert_eq!(
            Theme::from_id("light").activity_sponsor_rgb(),
            (0xbf, 0x39, 0x89)
        );
        for t in Theme::all() {
            assert_ne!(
                t.activity_sponsor_rgb(),
                t.activity_sponsor_hover_rgb(),
                "{}",
                t.label()
            );
        }
    }

    fn high_contrast_pair() -> [Theme; 2] {
        [Theme::from_id("hc-black"), Theme::from_id("hc-light")]
    }

    /// #1548: croft ships VS Code's two high contrast themes: pure black or
    /// white behind pure white or black text.
    #[test]
    fn croft_ships_dark_and_light_high_contrast_themes() {
        let [dark, light] = high_contrast_pair();
        assert_eq!(dark.label(), "High Contrast");
        assert_eq!(light.label(), "High Contrast Light");
        assert!(dark.high_contrast() && light.high_contrast());
        assert!(!dark.is_light() && light.is_light());
        assert_eq!(dark.editor_bg_rgb(), (0x00, 0x00, 0x00));
        assert_eq!(light.editor_bg_rgb(), (0xff, 0xff, 0xff));
        assert_eq!(dark.syntax().fg, (0xff, 0xff, 0xff));
        assert_eq!(light.syntax().fg, (0x00, 0x00, 0x00));
        // VS Code's high contrast focus colors carry the active chrome.
        assert_eq!(dark.accent_rgb(), (0xf3, 0x85, 0x18));
        assert_eq!(light.accent_rgb(), (0x0f, 0x4a, 0x85));
        assert!(!dark.gradient() && !light.gradient(), "no gradient chrome");
    }

    /// #1548: every code color reads at 7:1 (WCAG AAA) on its background,
    /// and every terminal color but the background's own at 4.5:1.
    #[test]
    fn high_contrast_code_and_terminal_colors_are_readable() {
        for t in high_contrast_pair() {
            let bg = t.editor_bg_rgb();
            let s = t.syntax();
            for (role, c) in [
                ("comment", s.comment),
                ("keyword", s.keyword),
                ("string", s.string),
                ("constant", s.constant),
                ("function", s.function),
                ("type", s.type_),
                ("tag", s.tag),
                ("fg", s.fg),
            ] {
                let r = contrast_ratio(c, bg);
                assert!(r >= 7.0, "{} {role} {c:?} reads at {r:.2}:1", t.id());
            }
            for (i, c) in t.ansi().iter().enumerate() {
                if *c == bg {
                    continue;
                }
                let r = contrast_ratio(*c, bg);
                assert!(r >= 4.5, "{} ansi {i} {c:?} reads at {r:.2}:1", t.id());
            }
            let tab = rgb(t.syntax().fg);
            assert_ne!(
                t.tab_active_bg(),
                tab,
                "{}: the active tab label shows",
                t.id()
            );
            let Color::Rgb(r, g, b) = t.tab_active_bg() else {
                panic!("tab fill is rgb");
            };
            assert!(
                contrast_ratio((r, g, b), t.syntax().fg) >= 7.0,
                "{}: the active tab's label reads on its fill",
                t.id()
            );
        }
    }

    /// #1548: croft's chrome greys (dim labels, hints, panel and popup
    /// fills) resolve to the pure foreground and background, and colored
    /// chrome keeps its hue but is lifted to 7:1.
    #[test]
    fn high_contrast_chrome_has_no_dim_text_or_grey_panels() {
        let [dark, light] = high_contrast_pair();
        for grey in [
            (0x6c, 0x76, 0x86),
            (0x80, 0x88, 0x98),
            (0x9d, 0xa5, 0xb4),
            (0xcc, 0xcc, 0xcc),
            (0xec, 0xef, 0xf4),
        ] {
            assert_eq!(dark.ui(rgb(grey)), Color::Rgb(0xff, 0xff, 0xff), "{grey:?}");
            assert_eq!(
                light.ui(rgb(grey)),
                Color::Rgb(0x00, 0x00, 0x00),
                "{grey:?}"
            );
        }
        for named in [Color::Gray, Color::DarkGray, Color::White] {
            assert_eq!(dark.ui(named), Color::Rgb(0xff, 0xff, 0xff), "{named:?}");
            assert_eq!(light.ui(named), Color::Rgb(0x00, 0x00, 0x00), "{named:?}");
        }
        for fill in [
            (0x16, 0x18, 0x1f),
            (0x14, 0x14, 0x14),
            (0x1e, 0x21, 0x2a),
            (0x2a, 0x2f, 0x3e),
        ] {
            assert_eq!(dark.ui(rgb(fill)), Color::Rgb(0x00, 0x00, 0x00), "{fill:?}");
            assert_eq!(
                light.ui(rgb(fill)),
                Color::Rgb(0xff, 0xff, 0xff),
                "{fill:?}"
            );
        }
        for t in [dark, light] {
            let bg = t.editor_bg_rgb();
            for hue in [
                (0x4e, 0x9a, 0xff),
                (0xe5, 0xc0, 0x7b),
                (0xf1, 0x4c, 0x4c),
                (0xa3, 0xbe, 0x8c),
                (0x6c, 0x7d, 0x9c),
            ] {
                let Color::Rgb(r, g, b) = t.ui(rgb(hue)) else {
                    panic!("rgb in, rgb out");
                };
                let ratio = contrast_ratio((r, g, b), bg);
                assert!(
                    ratio >= 7.0,
                    "{} {hue:?} -> {:?} at {ratio:.2}:1",
                    t.id(),
                    (r, g, b)
                );
            }
            // A tinted fill (a selection, a diff band) keeps its color: the
            // dark vocabulary's own on black, its light adaptation on white.
            let band = rgb((0x26, 0x4f, 0x78));
            let kept = if t.is_light() { light_ui(band) } else { band };
            assert_eq!(t.ui(band), kept, "{}", t.id());
            assert_eq!(t.ui(Color::Reset), Color::Reset);
        }
    }

    /// #1548: on High Contrast Light a saturated status foreground outside
    /// the light vocabulary (the breakpoint dot's red) stays a readable
    /// red, not paled by the light fallback into a grey fill and so into
    /// the white background.
    #[test]
    fn high_contrast_light_keeps_unmapped_status_hues_visible() {
        let light = Theme::from_id("hc-light");
        for hue in [(0xe5, 0x14, 0x00), (0x00, 0x7a, 0xcc), (0x10, 0xc0, 0x30)] {
            let Color::Rgb(r, g, b) = light.ui(rgb(hue)) else {
                panic!("rgb in, rgb out");
            };
            assert!(
                contrast_ratio((r, g, b), (0xff, 0xff, 0xff)) >= 7.0,
                "{hue:?} -> {:?}",
                (r, g, b)
            );
            assert!(
                r.max(g).max(b) - r.min(g).min(b) >= 0x30,
                "{hue:?} keeps its hue"
            );
        }
        // Negative: Croft Light's own fallback is unchanged.
        let croft = Theme::from_id("light");
        assert_eq!(
            croft.ui(rgb((0xe5, 0x14, 0x00))),
            rgb(light_fallback((0xe5, 0x14, 0x00)))
        );
    }

    /// #1548 negative: high contrast is opt-in per theme. Every other theme
    /// keeps its own chrome, including Croft Light's softer greys.
    #[test]
    fn only_the_high_contrast_themes_adapt_chrome_to_high_contrast() {
        for t in Theme::all() {
            assert_eq!(
                t.high_contrast(),
                matches!(t.id(), "hc-black" | "hc-light"),
                "{}",
                t.id()
            );
        }
        let light = Theme::from_id("light");
        assert_eq!(
            light.ui(Color::Rgb(0x8b, 0x93, 0xa1)),
            Color::Rgb(0x71, 0x71, 0x71),
            "Croft Light keeps its dim hint grey"
        );
        assert_eq!(
            Theme::BLACK.ui(Color::Rgb(0x6c, 0x76, 0x86)),
            Color::Rgb(0x6c, 0x76, 0x86)
        );
        assert!(
            contrast_ratio((0x6c, 0x76, 0x86), (0, 0, 0)) < 7.0,
            "the grey HC lifts is dim"
        );
    }

    #[test]
    fn croft_loch_draws_surfaces_on_croft_blacks_canvas() {
        let loch = Theme::from_id("loch");
        assert_eq!(loch.id(), "loch");
        assert_eq!(loch.label(), "Croft Loch");
        assert_eq!(loch.editor_bg_rgb(), (0x00, 0x00, 0x00));
        assert_eq!(loch.accent_rgb(), Theme::BLACK.accent_rgb());
        assert!(loch.gradient(), "the brand gradient marks focus");
        let s = loch.surfaces().expect("Croft Loch draws surfaces");
        assert_eq!(s.chrome, (0x0e, 0x10, 0x11));
        assert_eq!(s.raised, (0x15, 0x18, 0x19));
        assert_eq!(s.hairline, (0x23, 0x28, 0x2a));
        assert_eq!(s.muted, (0x7d, 0x87, 0x86));
        // The active tab wears the canvas so it joins the code beneath it.
        assert_eq!(loch.tab_active_bg(), loch.editor_bg());
        assert_eq!(loch.tab_strip_bg(), s.chrome());
    }

    #[test]
    fn only_croft_surface_themes_draw_surfaces() {
        for t in Theme::all() {
            assert_eq!(
                t.surfaces().is_some(),
                matches!(t.id(), "loch" | "present"),
                "{}",
                t.id()
            );
        }
        assert_eq!(Theme::BLACK.surfaces(), None);
    }

    #[test]
    fn only_croft_present_carries_ambient_glow() {
        for t in Theme::all() {
            assert_eq!(
                t.ambient_glow().is_some(),
                t.id() == "present",
                "{}",
                t.id()
            );
        }
        assert_eq!(Theme::LOCH.ambient_glow(), None);
        assert_eq!(Theme::BLACK.ambient_glow(), None);
    }

    #[test]
    fn croft_present_carries_ambient_glow_and_readable_palette() {
        let p = Theme::from_id("present");
        assert_eq!(p.id(), "present");
        assert_eq!(p.label(), "Croft Present");
        // Persisted configs written before the rename still resolve cleanly.
        assert_eq!(Theme::from_id("presentability"), Theme::PRESENT);
        assert_eq!(p.editor_bg_rgb(), (0x00, 0x00, 0x00));
        assert!(p.gradient(), "the brand gradient marks focus");
        let s = p.surfaces().expect("Croft Present draws surfaces");
        let glow = p
            .ambient_glow()
            .expect("Croft Present carries ambient glow");
        assert_eq!(glow, AmbientGlow::DEFAULT);
        assert_eq!(p.tab_active_bg(), p.editor_bg());
        assert_eq!(p.tab_strip_bg(), s.chrome());

        // Every syntax role clears WCAG 4.5:1 on pure black AND on the
        // brightest top-left teal and bottom-right amber glow corners.
        let canvas_peaks = [
            p.editor_bg_rgb(),
            glow.apply_to_surface(p.editor_bg_rgb(), 0.14, 0.06, 1.0),
            glow.apply_to_surface(p.editor_bg_rgb(), 0.88, 0.94, 1.0),
        ];
        let syn = p.syntax();
        for (role, ink) in [
            ("comment", syn.comment),
            ("keyword", syn.keyword),
            ("string", syn.string),
            ("constant", syn.constant),
            ("function", syn.function),
            ("type", syn.type_),
            ("tag", syn.tag),
            ("fg", syn.fg),
        ] {
            for bg in canvas_peaks {
                let ratio = contrast_ratio(ink, bg);
                assert!(ratio >= 4.5, "{role} on {bg:?} reads at {ratio:.2}:1");
            }
        }
        // Muted chrome text clears 4.5:1 even at the brightest chrome corners.
        for bg in [
            s.chrome,
            glow.apply_to_surface(s.chrome, 0.14, 0.06, 0.78),
            glow.apply_to_surface(s.chrome, 0.88, 0.94, 0.78),
        ] {
            let ratio = contrast_ratio(s.muted, bg);
            assert!(ratio >= 4.5, "muted chrome on {bg:?} reads at {ratio:.2}:1");
        }
    }

    #[test]
    fn ambient_glow_peaks_at_corners_and_settles_in_center() {
        let g = AmbientGlow::DEFAULT;
        let tl = g.sample(0.14, 0.06);
        let br = g.sample(0.88, 0.94);
        let center = g.sample(0.50, 0.50);
        let tr = g.sample(1.0, 0.0);
        let bl = g.sample(0.0, 1.0);
        // Top-left is cool teal (G, B > R); bottom-right is warm amber (R > G > B).
        assert_eq!(tl, g.top_left);
        assert!(tl.1 > tl.0 && tl.2 > tl.0, "TL reads teal: {tl:?}");
        assert_eq!(br, g.bottom_right);
        assert!(br.0 > br.1 && br.1 > br.2, "BR reads warm amber: {br:?}");
        // Opposite corners and center stay near obsidian black.
        assert_eq!(tr, (0, 0, 0));
        assert_eq!(bl, (0, 0, 0));
        assert!(luma(center) < 3.0, "center stays calm obsidian: {center:?}");
    }

    #[test]
    fn third_party_theme_can_declare_ambient_glow_with_defaults_or_custom_peaks() {
        let manifest = r##"
id = "custom-glow"
name = "Custom Glow"
api_version = 1

[[themes]]
id = "aurora-default"
label = "Aurora Default"
background = "#000000"
accent = "#4fb1a6"
selection = "#264f4a"
search = "#0b0d0e"
button = "#0e7e76"
surfaces = true
ambient_glow = true
osk_key = "#202020"
osk_special = "#181818"
osk_armed = "#0e7e76"

[[themes]]
id = "aurora-custom"
label = "Aurora Custom"
background = "#050508"
accent = "#88aaff"
selection = "#223344"
search = "#101218"
button = "#3355aa"
ambient_glow = true
glow_top_left = "#112233"
glow_bottom_right = "#331122"
osk_key = "#202020"
osk_special = "#181818"
osk_armed = "#3355aa"

[[themes]]
id = "aurora-malformed"
label = "Aurora Malformed"
background = "#050508"
accent = "#88aaff"
selection = "#223344"
search = "#101218"
button = "#3355aa"
ambient_glow = true
glow_top_left = "a€ab"
glow_bottom_right = "#a€ab"
osk_key = "#202020"
osk_special = "#181818"
osk_armed = "#3355aa"
"##;
        let m = crate::lsp::manifest::parse(manifest).expect("parses");
        let default_glow = Theme::from_decl(&m.themes[0]);
        assert_eq!(default_glow.ambient_glow(), Some(AmbientGlow::DEFAULT));
        let custom_glow = Theme::from_decl(&m.themes[1]);
        assert_eq!(
            custom_glow.ambient_glow(),
            Some(AmbientGlow {
                top_left: (0x11, 0x22, 0x33),
                bottom_right: (0x33, 0x11, 0x22),
            })
        );
        let malformed_glow = Theme::from_decl(&m.themes[2]);
        assert_eq!(
            malformed_glow.ambient_glow(),
            Some(AmbientGlow {
                top_left: (0, 0, 0),
                bottom_right: (0, 0, 0),
            })
        );
    }

    #[test]
    fn croft_loch_moves_the_navy_chrome_onto_its_surfaces() {
        let loch = Theme::from_id("loch");
        let s = loch.surfaces().unwrap();
        // Popup bodies, the navy selected row and the legacy blue accent.
        assert_eq!(loch.ui(Color::Rgb(0x16, 0x18, 0x1f)), s.raised());
        assert_eq!(loch.ui(Color::Rgb(0x1e, 0x3a, 0x6e)), loch.selection());
        assert_eq!(loch.ui(Color::Rgb(0x4e, 0x9a, 0xff)), loch.accent());
        assert_eq!(loch.ui(Color::Rgb(0x3b, 0x42, 0x52)), s.hairline());
        // A navy grey keeps its lightness and loses its blue cast.
        let Color::Rgb(r, g, b) = loch.ui(Color::Rgb(0x2a, 0x2f, 0x3e)) else {
            panic!("an RGB grey stays RGB");
        };
        assert!(b <= r + 6 && g <= r + 6, "no navy left: {r} {g} {b}");
        assert!((luma((r, g, b)) - luma((0x2a, 0x2f, 0x3e))).abs() < 3.0);
        // Status hues and named colors are left alone.
        for c in [
            Color::Rgb(0xf1, 0x4c, 0x4c),
            Color::Rgb(0xcc, 0xa7, 0x00),
            Color::Reset,
            Color::White,
            Color::DarkGray,
        ] {
            assert_eq!(loch.ui(c), c);
        }
    }

    /// #2020: the diff's removed and added rows stay red and green under
    /// the default theme and high contrast, instead of turning grey.
    #[test]
    fn diff_rows_keep_their_red_and_green_in_every_dark_theme() {
        let red = Color::Rgb(0x4a, 0x1f, 0x1f);
        let green = Color::Rgb(0x1f, 0x42, 0x2a);
        for t in [
            Theme::default(),
            Theme::LOCH,
            Theme::DARK_BLUE,
            Theme::from_id("hc-black"),
        ] {
            let Color::Rgb(r, g, b) = t.ui(red) else {
                panic!("{}: an RGB fill", t.label());
            };
            assert!(
                r > g + 0x20 && r > b + 0x20,
                "{}: removed reads red",
                t.label()
            );
            let Color::Rgb(r, g, b) = t.ui(green) else {
                panic!("{}: an RGB fill", t.label());
            };
            assert!(
                g > r + 0x20 && g > b + 0x10,
                "{}: added reads green",
                t.label()
            );
        }
    }

    #[test]
    fn a_surfaces_theme_that_names_no_tones_derives_them() {
        let manifest = r##"
id = "third-party"
name = "Third Party"
api_version = 1

[[themes]]
id = "slate"
label = "Slate"
background = "#101418"
accent = "#88aaff"
selection = "#223344"
search = "#141820"
button = "#3355aa"
surfaces = true
osk_key = "#202020"
osk_special = "#181818"
osk_armed = "#3355aa"
"##;
        let m = crate::lsp::manifest::parse(manifest).expect("parses");
        let t = Theme::from_decl(&m.themes[0]);
        let s = t.surfaces().expect("surfaces declared");
        // No gradient, and its overlays still get the card frame.
        assert!(!t.gradient());
        assert!(t.framed_overlays());
        let bg = (0x10, 0x14, 0x18);
        // Each tone steps further from the background than the last.
        assert!(luma(bg) < luma(s.chrome));
        assert!(luma(s.chrome) < luma(s.raised));
        assert!(luma(s.raised) < luma(s.hairline));
        assert!(luma(s.hairline) < luma(s.muted));
    }

    #[test]
    fn a_light_surfaces_theme_draws_its_chrome_roles_from_its_own_tones() {
        let manifest = r##"
id = "third-party-light"
name = "Third Party Light"
api_version = 1

[[themes]]
id = "paper"
label = "Paper"
background = "#fafafa"
accent = "#3366cc"
selection = "#cce0ff"
search = "#f0f0f0"
button = "#3366cc"
surfaces = true
raised = "#ffffff"
hairline = "#d8d8d8"
osk_key = "#e8e8e8"
osk_special = "#d8d8d8"
osk_armed = "#3366cc"
"##;
        let m = crate::lsp::manifest::parse(manifest).expect("parses");
        let t = Theme::from_decl(&m.themes[0]);
        assert!(t.is_light());
        // The chrome roles take the theme's declared tones...
        assert_eq!(t.ui(Color::Rgb(0x16, 0x18, 0x1f)), rgb((0xff, 0xff, 0xff)));
        assert_eq!(t.ui(Color::Rgb(0x3b, 0x42, 0x52)), rgb((0xd8, 0xd8, 0xd8)));
        assert_eq!(t.ui(Color::Rgb(0x1e, 0x3a, 0x6e)), t.selection());
        assert_eq!(t.ui(Color::Rgb(0x4e, 0x9a, 0xff)), t.accent());
        // ...and the rest lands where it does on any light theme.
        for c in [Color::White, Color::Rgb(0x9d, 0xa5, 0xb4), Color::Reset] {
            assert_eq!(t.ui(c), light_ui(c));
        }
    }

    /// #1024: on Croft Light, file icons (Python blue, HTML orange, JS yellow,
    /// default grey) keep readable >= 4.5:1 contrast via `icon_fg` instead of
    /// being washed into pale `#dee5eb` / `#f3e1dc` fills, and status-bar
    /// yellow/dirty hues reach >= 4.5:1 against `#e8e8e8`.
    #[test]
    fn croft_light_icon_fg_and_status_amber_meet_wcag_aa() {
        let light = Theme::from_id("light");
        let surfaces = [(0xff, 0xff, 0xff), (0xf3, 0xf3, 0xf3), (0xe8, 0xe8, 0xe8)];
        for (name, ext) in [
            ("app.py", ".py"),
            ("index.html", ".html"),
            ("app.js", ".js"),
            ("main.rs", ".rs"),
            ("notes.txt", ".txt"),
            ("sheet.xlsx", ".xlsx"),
        ] {
            let icon = crate::icons::for_path(name, ext);
            let Color::Rgb(r, g, b) = light.icon_fg(icon.color) else {
                panic!("{name}: expected rgb icon color");
            };
            for bg in surfaces {
                let ratio = contrast_ratio((r, g, b), bg);
                assert!(
                    ratio >= 4.5,
                    "{name}: icon color ({r:#x},{g:#x},{b:#x}) on {bg:?} had contrast {ratio:.2} < 4.5"
                );
            }
        }
        // Status amber (git dirty / warning yellow) on Croft Light status bar #e8e8e8.
        for dark_amber in [
            Color::Yellow,
            Color::Rgb(0xeb, 0xcb, 0x8b),
            Color::Rgb(0xe5, 0xc0, 0x7b),
            Color::Rgb(0xcc, 0xa7, 0x00),
        ] {
            let Color::Rgb(r, g, b) = light.ui(dark_amber) else {
                panic!("expected rgb amber");
            };
            let ratio = contrast_ratio((r, g, b), (0xe8, 0xe8, 0xe8));
            assert!(
                ratio >= 4.5,
                "amber {dark_amber:?} -> ({r:#x},{g:#x},{b:#x}) contrast {ratio:.2} < 4.5 on #e8e8e8"
            );
        }
        // Search-highlight gold carries BLACK text, so it must keep >= 4.5:1
        // contrast against black on Croft Light.
        let Color::Rgb(gr, gg, gb) = light.ui(Color::Rgb(0xff, 0xd7, 0x4a)) else {
            panic!("expected rgb search highlight gold");
        };
        assert!(
            contrast_ratio((0, 0, 0), (gr, gg, gb)) >= 4.5,
            "black text on light search-highlight gold ({gr:#x},{gg:#x},{gb:#x}) must meet WCAG AA"
        );
        // Negative: dark themes pass icon colors straight through `ui`.
        let black = Theme::BLACK;
        let py = crate::icons::for_path("app.py", ".py").color;
        assert_eq!(black.icon_fg(py), black.ui(py));
    }
}
