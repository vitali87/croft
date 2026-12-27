//! SVG file preview rasterisation (#175): parse with usvg, render with
//! resvg into a PNG the existing image-overlay pipeline consumes
//! unchanged. The fontdb behind `<text>` elements is built lazily on the
//! FIRST preview — never at startup, where init_graphics' icon bake is
//! the critical path and codicons contain no text.

use std::sync::OnceLock;

/// Longest raster edge. High enough that any pane (retina cells
/// included) downscales rather than upscales, small enough that encode
/// and overlay bake stay instant. Matches the PDF path's philosophy:
/// one fixed-quality raster per open, no re-render on pane resize.
pub const RASTER_LONG_EDGE: u32 = 1600;

/// Source-size cap: an SVG is XML, and pathological megabyte-scale
/// documents belong in the text editor, not the parser.
pub const MAX_SVG_BYTES: u64 = 20 * 1024 * 1024;

/// Deepest element nesting the preview will parse. usvg's XML parser
/// recurses per level with no limit of its own, and running out of stack
/// aborts the whole process (#1135); real SVGs nest a few dozen levels.
pub const MAX_SVG_DEPTH: usize = 256;

/// Entity references the XML parser expands inside one another before
/// it gives up (roxmltree's loop guard): the most times one entity
/// value's markup can stack on a single path.
const ENTITY_EXPANSION_DEPTH: usize = 10;

/// The deepest element nesting the parser can reach in `svg`, from a
/// linear scan that never recurses per level. Comments, CDATA,
/// processing instructions and declarations open no element; attribute
/// values are skipped whole, so a `>` or `/>` quoted inside one ends
/// nothing. Markup quoted in a declaration (an entity value) is counted
/// as if every expansion stacked it, since the parser expands `&name;`
/// in place. Stops early once the depth passes `limit`, so a refused
/// file costs no more than its first `limit` levels.
pub fn nesting_depth(svg: &[u8], limit: usize) -> usize {
    let (mut depth, mut max, mut i) = (0usize, 0usize, 0usize);
    let mut quoted = 0usize;
    let worst = |max: usize, quoted: usize| {
        max.saturating_add(quoted.saturating_mul(ENTITY_EXPANSION_DEPTH))
    };
    while i < svg.len() && worst(max, quoted) <= limit {
        if svg[i] != b'<' {
            i += 1;
            continue;
        }
        let rest = &svg[i..];
        if rest.starts_with(b"<!--") {
            i = find(svg, i + 4, b"-->");
        } else if rest.starts_with(b"<![CDATA[") {
            i = find(svg, i + 9, b"]]>");
        } else if rest.starts_with(b"<?") {
            i = find(svg, i + 2, b"?>");
        } else if rest.starts_with(b"<!") {
            let (end, deepest) = skip_declaration(svg, i + 2, limit);
            quoted = quoted.max(deepest);
            i = end;
        } else if rest.starts_with(b"</") {
            depth = depth.saturating_sub(1);
            i = find(svg, i + 2, b">");
        } else {
            let mut j = i + 1;
            let mut quote = None;
            while j < svg.len() {
                match (quote, svg[j]) {
                    (Some(q), c) if c == q => quote = None,
                    (None, b'"' | b'\'') => quote = Some(svg[j]),
                    (None, b'>') => break,
                    _ => {}
                }
                j += 1;
            }
            if svg.get(j.wrapping_sub(1)) != Some(&b'/') || quote.is_some() {
                depth += 1;
                max = max.max(depth);
            }
            i = j + 1;
        }
    }
    worst(max, quoted)
}

/// The index just past the first `pat` at or after `from`, or the end.
fn find(svg: &[u8], from: usize, pat: &[u8]) -> usize {
    svg.get(from..)
        .and_then(|rest| rest.windows(pat.len()).position(|w| w == pat))
        .map_or(svg.len(), |i| from + i + pat.len())
}

/// Skips a `<!...>` declaration whose body starts at `from`. Quoted
/// literals are skipped whole, and only an unquoted `[` opens a DOCTYPE's
/// internal subset, which ends at its unquoted `]` (comments and
/// processing instructions inside it skipped). A subset that never ends
/// resumes the scan right after its `[`, so nothing after it goes
/// uncounted. Returns where the scan resumes and the deepest nesting
/// written inside any literal.
fn skip_declaration(svg: &[u8], from: usize, limit: usize) -> (usize, usize) {
    let (mut j, mut deepest, mut subset) = (from, 0usize, None);
    while j < svg.len() {
        let rest = &svg[j..];
        match svg[j] {
            q @ (b'"' | b'\'') => {
                let close = rest[1..].iter().position(|&c| c == q);
                let end = close.map_or(svg.len(), |k| j + 1 + k);
                deepest = deepest.max(nesting_depth(&svg[j + 1..end], limit));
                j = end + 1;
                continue;
            }
            b'<' if subset.is_some() && rest.starts_with(b"<!--") => {
                j = find(svg, j + 4, b"-->");
                continue;
            }
            b'<' if subset.is_some() && rest.starts_with(b"<?") => {
                j = find(svg, j + 2, b"?>");
                continue;
            }
            b'[' if subset.is_none() => subset = Some(j + 1),
            b']' if subset.is_some() => {
                return (find(svg, j + 1, b">"), deepest);
            }
            b'>' if subset.is_none() => return (j + 1, deepest),
            _ => {}
        }
        j += 1;
    }
    (subset.unwrap_or(svg.len()), deepest)
}

fn fontdb() -> &'static resvg::usvg::fontdb::Database {
    static DB: OnceLock<resvg::usvg::fontdb::Database> = OnceLock::new();
    DB.get_or_init(|| {
        use resvg::usvg::fontdb::{Family, Query};
        let mut db = resvg::usvg::fontdb::Database::new();
        db.load_system_fonts();
        // fontdb's generic-family defaults name fonts (Arial, Times New
        // Roman) that plain Linux boxes rarely install, and an
        // unresolvable family drops the text run entirely. When the
        // generics resolve to nothing, remap them all to whatever face
        // the host actually has — imperfect typography beats invisible
        // text.
        let generics_resolve = db
            .query(&Query {
                families: &[Family::SansSerif, Family::Serif, Family::Monospace],
                ..Default::default()
            })
            .is_some();
        if !generics_resolve {
            let first = db.faces().next().map(|f| f.families[0].0.clone());
            if let Some(name) = first {
                db.set_sans_serif_family(name.clone());
                db.set_serif_family(name.clone());
                db.set_monospace_family(name.clone());
                db.set_cursive_family(name.clone());
                db.set_fantasy_family(name);
            }
        }
        db
    })
}

/// True when the host has any fonts for `<text>` to shape with. Test
/// hook: a fontless container renders text as nothing, which is a host
/// property, not a defect to assert on.
#[cfg(any(test, feature = "test-hooks"))]
pub fn has_fonts() -> bool {
    fontdb().faces().next().is_some()
}

/// Rasterise `svg` to PNG bytes. The output preserves the source aspect
/// ratio, scaled so the longest edge is [`RASTER_LONG_EDGE`] (never
/// upscaled past 8x natural size, so a 16px icon stays a crisp small
/// image instead of a 1600px blur). Returns the PNG plus its pixel
/// dimensions.
pub fn rasterize(svg: &[u8]) -> Result<(Vec<u8>, u32, u32), String> {
    render(svg).map(|r| (r.png, r.pixels.0, r.pixels.1))
}

/// A rendered SVG: the raster the image pipeline shows, and the size of the
/// drawing it was rendered from.
pub struct Raster {
    pub png: Vec<u8>,
    /// The PNG's pixel size, scaled toward [`RASTER_LONG_EDGE`]: a choice of
    /// croft's rendering quality, not the drawing's size.
    pub pixels: (u32, u32),
    /// The SVG's own size (#1008), the size to show a user.
    pub natural: NaturalSize,
}

/// An SVG's own size, as opposed to the raster croft renders it at.
#[derive(Debug, Clone, PartialEq)]
pub enum NaturalSize {
    /// CSS pixels: its `width` and `height`, or its viewBox's when it names
    /// none, with units such as `mm` converted at 96 per inch.
    Px(f32, f32),
    /// Its root `width` and `height` as written, when they are relative
    /// (`50%`, or absent, which means `100%`) and no viewBox gives them
    /// something to be relative to. Such an SVG takes its size from where it
    /// is placed; usvg's 100×100 fallback says nothing about the drawing.
    Relative(String, String),
}

/// The root's [`NaturalSize::Relative`] size, if it has no size of its own.
fn relative_size(root: resvg::usvg::roxmltree::Node) -> Option<NaturalSize> {
    if root.has_attribute("viewBox") {
        return None;
    }
    let w = root.attribute("width").map_or("100%", str::trim);
    let h = root.attribute("height").map_or("100%", str::trim);
    (w.ends_with('%') || h.ends_with('%'))
        .then(|| NaturalSize::Relative(w.to_string(), h.to_string()))
}

/// [`rasterize`], keeping the SVG's own size beside the raster's.
pub fn render(svg: &[u8]) -> Result<Raster, String> {
    if nesting_depth(svg, MAX_SVG_DEPTH) > MAX_SVG_DEPTH {
        return Err(format!(
            "SVG nested too deeply to render (over {MAX_SVG_DEPTH} levels)"
        ));
    }
    let opts = resvg::usvg::Options {
        fontdb: std::sync::Arc::new(fontdb().clone()),
        // The fallback for text WITHOUT a font-family: usvg's default is
        // "Times New Roman", unresolvable on most Linux hosts; the
        // generic goes through the fontdb mappings fixed up above.
        font_family: String::from("sans-serif"),
        ..Default::default()
    };
    // Parsed once, as `Tree::from_data` would, so the root's own `width`
    // and `height` can be read before usvg resolves them.
    let decompressed;
    let data = if svg.starts_with(&[0x1f, 0x8b]) {
        decompressed = resvg::usvg::decompress_svgz(svg).map_err(|e| e.to_string())?;
        &decompressed[..]
    } else {
        svg
    };
    let text = std::str::from_utf8(data).map_err(|_| String::from("SVG data is not UTF-8"))?;
    let xml = resvg::usvg::roxmltree::ParsingOptions {
        allow_dtd: true,
        ..Default::default()
    };
    let doc = resvg::usvg::roxmltree::Document::parse_with_options(text, xml)
        .map_err(|e| e.to_string())?;
    let tree = resvg::usvg::Tree::from_xmltree(&doc, &opts).map_err(|e| e.to_string())?;
    let size = tree.size();
    let (nw, nh) = (size.width().max(1.0), size.height().max(1.0));
    let long = nw.max(nh);
    let scale = (RASTER_LONG_EDGE as f32 / long).min(8.0);
    let (w, h) = (
        (nw * scale).round().max(1.0) as u32,
        (nh * scale).round().max(1.0) as u32,
    );
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h)
        .ok_or_else(|| String::from("raster dimensions overflow"))?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    // tiny-skia stores premultiplied RGBA; the PNG wants straight.
    let mut rgba = pixmap.data().to_vec();
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3] as u16;
        if a > 0 && a < 255 {
            px[0] = (px[0] as u16 * 255 / a).min(255) as u8;
            px[1] = (px[1] as u16 * 255 / a).min(255) as u8;
            px[2] = (px[2] as u16 * 255 / a).min(255) as u8;
        }
    }
    let img = image::RgbaImage::from_raw(w, h, rgba)
        .ok_or_else(|| String::from("raster buffer size mismatch"))?;
    let mut png = std::io::Cursor::new(Vec::new());
    img.write_to(&mut png, image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(Raster {
        png: png.into_inner(),
        pixels: (w, h),
        natural: relative_size(doc.root_element())
            .unwrap_or(NaturalSize::Px(size.width(), size.height())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Shapes rasterise to a decodable PNG scaled to `RASTER_LONG_EDGE`, tiny
    /// icons cap at 8x upscaling, and malformed input errors without panicking.
    #[test]
    fn rasterize_scales_renders_pixels_and_rejects_invalid_input() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="400" height="200">
            <rect x="0" y="0" width="400" height="200" fill="#ff0000"/>
        </svg>"##;
        let (png, w, h) = rasterize(svg).unwrap();
        assert_eq!((w, h), (RASTER_LONG_EDGE, RASTER_LONG_EDGE / 2));
        let img = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(img.dimensions(), (w, h));
        let px = img.get_pixel(w / 2, h / 2);
        assert_eq!((px[0], px[1], px[2], px[3]), (255, 0, 0, 255), "solid red");

        let tiny = br##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16">
            <circle cx="8" cy="8" r="8" fill="#00ff00"/>
        </svg>"##;
        let (_, w, h) = rasterize(tiny).unwrap();
        assert_eq!((w, h), (128, 128), "16px icon caps at 8x, not 1600px");

        let _ = rasterize(b"<svg"); // truncated: any Result, no panic
        assert!(rasterize(b"not xml at all").is_err());
        assert!(rasterize(b"").is_err());
    }

    /// `render` reports the SVG's own size (CSS pixels, viewBox, physical
    /// units, or relative percentages without a viewBox) separately from the
    /// scaled raster size (#1008).
    #[test]
    fn render_reports_natural_size_px_and_relative() {
        let sized = br##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="100">
            <rect width="200" height="100" fill="#0000ff"/>
        </svg>"##;
        let r = render(sized).unwrap();
        assert_eq!(r.pixels, (1600, 800));
        assert_eq!(r.natural, NaturalSize::Px(200.0, 100.0));

        let relative = |w: &str, h: &str| NaturalSize::Relative(w.into(), h.into());
        let cases = [
            (
                "viewBox only",
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 50 25"/>"#,
                NaturalSize::Px(50.0, 25.0),
            ),
            (
                "physical units at 96px/in",
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="1in" height="0.5in"/>"#,
                NaturalSize::Px(96.0, 48.0),
            ),
            (
                "percentage width and height without viewBox",
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="50%" height="50%"/>"#,
                relative("50%", "50%"),
            ),
            (
                "omitted width and height defaults to 100%",
                r#"<svg xmlns="http://www.w3.org/2000/svg"/>"#,
                relative("100%", "100%"),
            ),
            (
                "mixed explicit width and implicit 100% height",
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="200"/>"#,
                relative("200", "100%"),
            ),
            (
                "percentage width resolves against viewBox",
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="50%" viewBox="0 0 80 40"/>"#,
                NaturalSize::Px(40.0, 40.0),
            ),
        ];
        for (label, svg, expected) in cases {
            assert_eq!(render(svg.as_bytes()).unwrap().natural, expected, "{label}");
        }
    }

    #[test]
    fn text_elements_shape_when_the_host_has_fonts() {
        if !has_fonts() {
            // A fontless container cannot shape text; nothing to assert.
            return;
        }
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="200" height="60">
            <text x="10" y="40" font-size="40" fill="#000000">Hi</text>
        </svg>"##;
        let (png, w, h) = rasterize(svg).unwrap();
        let img = image::load_from_memory(&png).unwrap().to_rgba8();
        let inked = img.pixels().filter(|p| p[3] > 0).count();
        assert!(
            inked > 100,
            "text must rasterise to visible pixels, got {inked} inked of {}",
            w * h
        );
    }

    fn nested(levels: usize) -> Vec<u8> {
        let mut s =
            String::from(r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">"#);
        s.push_str(&"<g>".repeat(levels));
        s.push_str(r##"<rect width="5" height="5" fill="#0000ff"/>"##);
        s.push_str(&"</g>".repeat(levels));
        s.push_str("</svg>");
        s.into_bytes()
    }

    fn wrapped(prolog: &str, levels: usize) -> Vec<u8> {
        let mut s = String::from(prolog);
        s.push_str(&String::from_utf8(nested(levels)).unwrap());
        s.into_bytes()
    }

    /// `nesting_depth` skips non-element XML constructs, multiplies markup
    /// inside entity values by `ENTITY_EXPANSION_DEPTH`, handles subset-less
    /// DOCTYPEs, and stops once `limit` is passed.
    #[test]
    fn nesting_depth_counts_xml_constructs_and_limits_scan() {
        let cases: [(&str, &[u8], usize); 6] = [
            (
                "self-closing and siblings",
                b"<svg><g><g/></g><g></g></svg>",
                2,
            ),
            (
                "PI and DOCTYPE entity with >",
                br#"<?xml version="1.0"?><!DOCTYPE svg [<!ENTITY a "x>y">]><svg></svg>"#,
                1,
            ),
            (
                "comments and CDATA",
                b"<svg><!-- <g><g><g> --><![CDATA[<g><g>]]></svg>",
                1,
            ),
            (
                "quoted /> and > in attributes",
                br#"<svg><g a="/>" b='>'><rect/></g></svg>"#,
                2,
            ),
            ("unbalanced tags still count", b"<svg><g></svg>", 2),
            (
                "entity markup counts per expansion",
                br#"<!DOCTYPE svg [<!ENTITY a "<g><g>x</g></g>">]><svg>&a;</svg>"#,
                1 + 2 * ENTITY_EXPANSION_DEPTH,
            ),
        ];
        for (label, svg, expected) in cases {
            assert_eq!(nesting_depth(svg, usize::MAX), expected, "{label}");
        }

        // DOCTYPE without an internal subset ends at its first unquoted `>`.
        let doctype_only = wrapped(r#"<!DOCTYPE svg SYSTEM "x>y.dtd">"#, 3);
        assert_eq!(nesting_depth(&doctype_only, usize::MAX), 4);

        // Scan stops immediately once `limit` is exceeded.
        assert_eq!(
            nesting_depth(&nested(50_000), MAX_SVG_DEPTH),
            MAX_SVG_DEPTH + 1
        );
        assert_eq!(nesting_depth(&nested(3), MAX_SVG_DEPTH), 4);
    }

    /// Deeply nested SVGs and DOCTYPE/entity obfuscations are refused before
    /// XML parsing overflows the stack (#1135), while ordinary nesting and
    /// plain namespace entities still render.
    #[test]
    fn deep_nesting_and_doctype_bypasses_are_refused_while_safe_svgs_render() {
        let mut deep_entity = format!(
            r#"<!DOCTYPE svg [ <!ENTITY deep "{}{}"> ]>"#,
            "<g>".repeat(50_000),
            "</g>".repeat(50_000)
        );
        deep_entity.push_str(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">&deep;</svg>"#,
        );

        let refused = [
            ("plain deep nesting", nested(50_000)),
            (
                "quoted [ in DOCTYPE system id",
                wrapped(r#"<!DOCTYPE svg SYSTEM "a[b.dtd">"#, 50_000),
            ),
            (
                "unterminated internal subset",
                wrapped("<!DOCTYPE svg [ <!ENTITY a 'b'> >", 50_000),
            ),
            (
                "quoted ]> in entity value",
                wrapped(r#"<!DOCTYPE svg [ <!ENTITY a "]>"> ]>"#, 50_000),
            ),
            ("nesting hidden in entity", deep_entity.into_bytes()),
        ];
        for (label, svg) in refused {
            assert!(
                nesting_depth(&svg, MAX_SVG_DEPTH) > MAX_SVG_DEPTH,
                "{label}"
            );
            let err = rasterize(&svg).unwrap_err();
            assert!(err.contains("nested too deeply"), "{label}: {err}");
        }

        // Negative: ordinary nesting and Illustrator-style plain entities render.
        let ordinary = nested(100);
        let illustrator = wrapped(
            r#"<?xml version="1.0"?>
<!DOCTYPE svg PUBLIC "-//W3C//DTD SVG 1.1//EN" "http://www.w3.org/Graphics/SVG/1.1/DTD/svg11.dtd" [
  <!ENTITY ns_svg "http://www.w3.org/2000/svg">
  <!-- a comment with ]> in it -->
]>
"#,
            100,
        );
        assert_eq!(nesting_depth(&illustrator, usize::MAX), 101);
        for (label, svg) in [
            ("ordinary nesting", ordinary),
            ("plain entities", illustrator),
        ] {
            let (png, _, _) = rasterize(&svg).unwrap();
            let img = image::load_from_memory(&png).unwrap().to_rgba8();
            assert!(
                img.pixels().any(|p| p[2] == 255 && p[3] == 255),
                "{label}: the rect draws"
            );
        }
    }
}
