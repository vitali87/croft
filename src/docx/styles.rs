//! Resolve Word and OpenDocument styles for the Markdown preview. Read the
//! style tables once. A paragraph keeps only its resolved properties.

use super::{NORMALIZE_XML_VERSION, md_escape};
use quick_xml::{
    Decoder, Reader,
    events::{BytesStart, Event},
};
use std::collections::HashMap;

pub(super) fn attr(e: &BytesStart<'_>, dec: Decoder, key: &[u8]) -> Option<String> {
    let a = e
        .attributes()
        .flatten()
        .find(|a| a.key.local_name().as_ref() == key)?;
    // A style name or destination can be referenced repeatedly by a tiny ID.
    if a.value.len() > 4096 {
        return None;
    }
    a.decoded_and_normalized_value(NORMALIZE_XML_VERSION, dec)
        .ok()
        .map(|s| s.into_owned())
}

fn on(value: &str) -> bool {
    !matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "off" | "false" | "0" | "none" | "normal"
    )
}

/// An explicit "off" must cancel an inherited property.
#[derive(Clone, Copy, Default)]
pub(super) struct TextStyle {
    bold: Option<bool>,
    italic: Option<bool>,
    strike: Option<bool>,
    underline: Option<bool>,
}

impl TextStyle {
    pub(super) fn over(self, parent: Self) -> Self {
        Self {
            bold: self.bold.or(parent.bold),
            italic: self.italic.or(parent.italic),
            strike: self.strike.or(parent.strike),
            underline: self.underline.or(parent.underline),
        }
    }

    pub(super) fn word(&mut self, e: &BytesStart<'_>, dec: Decoder) {
        let slot = match e.local_name().as_ref() {
            b"b" => &mut self.bold,
            b"i" => &mut self.italic,
            b"strike" | b"dstrike" => &mut self.strike,
            b"u" => &mut self.underline,
            _ => return,
        };
        *slot = Some(attr(e, dec, b"val").is_none_or(|v| on(&v)));
    }

    fn odt(&mut self, e: &BytesStart<'_>, dec: Decoder) {
        self.bold = attr(e, dec, b"font-weight")
            .map(|v| v == "bold" || v.parse::<u32>().is_ok_and(|n| n >= 600));
        self.italic =
            attr(e, dec, b"font-style").map(|v| matches!(v.as_str(), "italic" | "oblique"));
        self.strike = attr(e, dec, b"text-line-through-style").map(|v| on(&v));
        self.underline = attr(e, dec, b"text-underline-style").map(|v| on(&v));
    }

    /// Markdown delimiters must sit inside a run's leading/trailing spaces.
    pub(super) fn push(self, out: &mut String, raw: &str) {
        let text = raw.trim();
        if text.is_empty() {
            out.push_str(raw);
            return;
        }
        let lead = raw.len() - raw.trim_start().len();
        out.push_str(&raw[..lead]);
        let markers = [
            (self.underline, "<u>", "</u>"),
            (self.strike, "~~", "~~"),
            (self.bold, "**", "**"),
            (self.italic, "*", "*"),
        ];
        for (active, open, _) in markers {
            if active == Some(true) {
                out.push_str(open);
            }
        }
        out.push_str(&md_escape(text));
        for (active, _, close) in markers.into_iter().rev() {
            if active == Some(true) {
                out.push_str(close);
            }
        }
        out.push_str(&raw[lead + text.len()..]);
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct Paragraph {
    pub heading: Option<usize>,
    pub run: TextStyle,
    number: Option<u32>,
    level: Option<usize>,
    builtin: Option<(bool, usize)>,
    listed: bool,
}

impl Paragraph {
    pub(super) fn property(&mut self, e: &BytesStart<'_>, dec: Decoder) {
        let val = || attr(e, dec, b"val");
        match e.local_name().as_ref() {
            b"outlineLvl" => {
                self.heading = val()
                    .and_then(|v| v.parse::<usize>().ok())
                    .map(|n| if n < 9 { (n + 1).min(6) } else { 0 })
            }
            b"numPr" => self.listed = true,
            b"numId" => self.number = val().and_then(|v| v.parse().ok()),
            b"ilvl" => {
                self.level = val()
                    .and_then(|v| v.parse::<usize>().ok())
                    .map(|n| n.min(8))
            }
            _ => {}
        }
    }

    fn inherit(&mut self, base: Self) {
        self.heading = self.heading.or(base.heading);
        self.number = self.number.or(base.number);
        self.level = self.level.or(base.level);
        self.builtin = self.builtin.or(base.builtin);
        self.listed |= base.listed;
        self.run = self.run.over(base.run);
    }

    fn label(&mut self, label: &str) {
        let label = label
            .split_ascii_whitespace()
            .collect::<String>()
            .to_ascii_lowercase();
        let index = |s: &str| s.parse::<usize>().ok().filter(|n| (1..=9).contains(n));
        self.heading = self.heading.or_else(|| match label.as_str() {
            "title" => Some(1),
            "subtitle" => Some(2),
            _ => label
                .strip_prefix("heading")
                .and_then(index)
                .map(|n| n.min(6)),
        });
        for (name, ordered) in [("listbullet", false), ("listnumber", true)] {
            if let Some(suffix) = label.strip_prefix(name)
                && let Some(level) = if suffix.is_empty() {
                    Some(1)
                } else {
                    index(suffix)
                }
            {
                self.builtin.get_or_insert((ordered, level - 1));
            }
        }
    }

    pub(super) fn list(&self, defs: &Numbering) -> Option<ListItem> {
        if self.number == Some(0)
            || !(self.listed || self.number.is_some() || self.builtin.is_some())
        {
            return None;
        }
        let (ordered, default_level) = self.builtin.unwrap_or_default();
        let depth = self.level.unwrap_or(0).max(default_level);
        let id = self.number.unwrap_or(0);
        let kind = defs
            .level(id, depth)
            .or_else(|| defs.level(id, 0))
            .unwrap_or(Level { ordered, start: 1 });
        Some(ListItem {
            depth,
            id,
            ordered: kind.ordered,
            start: kind.start,
        })
    }
}

#[derive(Default)]
pub(super) struct Styles {
    by_id: HashMap<String, (Option<String>, Paragraph)>,
    odt_lists: HashMap<String, [bool; 9]>,
}

impl Styles {
    pub(super) fn word(xml: &str) -> Self {
        let mut styles = Self::default();
        let mut r = Reader::from_str(xml);
        let dec = r.decoder();
        let mut current = None;
        let mut parent = None;
        let mut style = Paragraph::default();
        let mut in_run = false;
        while let Ok(ev) = r.read_event() {
            match ev {
                Event::Start(e) if e.local_name().as_ref() == b"style" => {
                    current = attr(&e, dec, b"styleId");
                    parent = None;
                    style = Paragraph::default();
                }
                Event::Start(e) if e.local_name().as_ref() == b"rPr" => in_run = true,
                Event::End(e) if e.local_name().as_ref() == b"rPr" => in_run = false,
                Event::Start(e) | Event::Empty(e) if current.is_some() => {
                    match e.local_name().as_ref() {
                        b"name" => {
                            if let Some(name) = attr(&e, dec, b"val") {
                                style.label(&name);
                            }
                        }
                        b"basedOn" => parent = attr(&e, dec, b"val"),
                        _ if in_run => style.run.word(&e, dec),
                        _ => style.property(&e, dec),
                    }
                }
                Event::End(e) if e.local_name().as_ref() == b"style" => {
                    if let Some(id) = current.take() {
                        style.label(&id);
                        styles.by_id.insert(id, (parent.take(), style));
                    }
                }
                Event::Eof => break,
                _ => {}
            }
        }
        styles
    }

    pub(super) fn read_odt(&mut self, xml: &str) {
        let mut r = Reader::from_str(xml);
        let dec = r.decoder();
        let mut current = None;
        let mut parent = None;
        let mut style = Paragraph::default();
        let mut list = None;
        while let Ok(ev) = r.read_event() {
            match ev {
                Event::Start(e) if e.local_name().as_ref() == b"style" => {
                    current = attr(&e, dec, b"name");
                    parent = attr(&e, dec, b"parent-style-name");
                    style = Paragraph::default();
                }
                Event::Start(e) if e.local_name().as_ref() == b"list-style" => {
                    list = attr(&e, dec, b"name")
                }
                Event::Start(e) | Event::Empty(e) => match e.local_name().as_ref() {
                    b"text-properties" if current.is_some() => style.run.odt(&e, dec),
                    b"list-level-style-number" => {
                        if let Some(name) = list.as_ref()
                            && let Some(n) =
                                attr(&e, dec, b"level").and_then(|v| v.parse::<usize>().ok())
                            && (1..=9).contains(&n)
                        {
                            self.odt_lists.entry(name.clone()).or_default()[n - 1] = true;
                        }
                    }
                    _ => {}
                },
                Event::End(e) if e.local_name().as_ref() == b"style" => {
                    if let Some(id) = current.take() {
                        self.by_id.insert(id, (parent.take(), style));
                    }
                }
                Event::End(e) if e.local_name().as_ref() == b"list-style" => list = None,
                Event::Eof => break,
                _ => {}
            }
        }
    }

    pub(super) fn list_levels(&self, name: &str) -> [bool; 9] {
        self.odt_lists.get(name).copied().unwrap_or_default()
    }

    pub(super) fn resolve<'a>(&'a self, mut id: &'a str) -> Paragraph {
        let mut result = Paragraph::default();
        // Bound the work of cyclic or excessively long inheritance chains.
        for _ in 0..32 {
            let Some((base, style)) = self.by_id.get(id) else {
                result.label(id);
                break;
            };
            result.inherit(*style);
            let Some(next) = base.as_deref() else { break };
            id = next;
        }
        result
    }
}

#[derive(Clone, Copy)]
struct Level {
    ordered: bool,
    start: u32,
}

#[derive(Default)]
pub(super) struct Numbering {
    levels: HashMap<(u32, usize), Level>,
    instances: HashMap<u32, u32>,
    overrides: HashMap<(u32, usize), Level>,
    starts: HashMap<(u32, usize), u32>,
}

impl Numbering {
    fn level(&self, id: u32, depth: usize) -> Option<Level> {
        let mut level = self
            .overrides
            .get(&(id, depth))
            .or_else(|| self.levels.get(&(*self.instances.get(&id)?, depth)))
            .copied()?;
        if let Some(start) = self.starts.get(&(id, depth)) {
            level.start = *start;
        }
        Some(level)
    }

    pub(super) fn read(xml: &str) -> Self {
        let mut out = Self::default();
        let mut r = Reader::from_str(xml);
        let dec = r.decoder();
        let (mut abstract_id, mut instance, mut over, mut level) = (None, None, None, None);
        while let Ok(ev) = r.read_event() {
            match ev {
                Event::Start(e) | Event::Empty(e) => {
                    let number =
                        |key: &[u8]| attr(&e, dec, key).and_then(|v| v.parse::<u32>().ok());
                    let depth = || number(b"ilvl").unwrap_or_default().min(8) as usize;
                    match e.local_name().as_ref() {
                        b"abstractNum" => abstract_id = number(b"abstractNumId"),
                        b"num" => instance = number(b"numId"),
                        b"abstractNumId" => {
                            if let (Some(id), Some(base)) = (instance, number(b"val")) {
                                out.instances.insert(id, base);
                            }
                        }
                        b"lvlOverride" => over = Some(depth()),
                        b"startOverride" => {
                            if let (Some(id), Some(d), Some(n)) = (instance, over, number(b"val")) {
                                out.starts.insert((id, d), n);
                            }
                        }
                        b"lvl" => {
                            level = Some((
                                depth(),
                                Level {
                                    ordered: false,
                                    start: 1,
                                },
                            ))
                        }
                        b"numFmt" => {
                            if let (Some((_, l)), Some(fmt)) = (&mut level, attr(&e, dec, b"val")) {
                                l.ordered = !matches!(fmt.as_str(), "none" | "bullet");
                            }
                        }
                        b"start" => {
                            if let (Some((_, l)), Some(n)) = (&mut level, number(b"val")) {
                                l.start = n;
                            }
                        }
                        _ => {}
                    }
                }
                Event::End(e) => match e.local_name().as_ref() {
                    b"lvl" => {
                        if let Some((depth, l)) = level.take() {
                            if let Some(id) = instance {
                                out.overrides.insert((id, depth), l);
                            } else if let Some(id) = abstract_id {
                                out.levels.insert((id, depth), l);
                            }
                        }
                    }
                    b"lvlOverride" => over = None,
                    b"num" => instance = None,
                    b"abstractNum" => abstract_id = None,
                    _ => {}
                },
                Event::Eof => break,
                _ => {}
            }
        }
        out
    }
}

pub(super) struct ListItem {
    pub depth: usize,
    pub id: u32,
    pub ordered: bool,
    pub start: u32,
}

#[derive(Default)]
pub(super) struct List {
    // Each child begins where the parent's text starts, including "10. ".
    levels: Vec<(u32, bool, u32, usize)>,
}

impl List {
    pub(super) fn push(&mut self, md: &mut String, text: &str, item: Option<ListItem>) {
        let Some(item) = item else {
            self.finish(md);
            md.push_str(text);
            md.push_str("\n\n");
            return;
        };
        let depth = item.depth.min(self.levels.len()).min(8);
        self.levels.truncate(depth + 1);
        let next = self
            .levels
            .get(depth)
            .filter(|(id, ordered, _, _)| *id == item.id && *ordered == item.ordered)
            .map_or(item.start, |l| l.2.saturating_add(1))
            .min(999_999_999);
        self.levels.truncate(depth);
        let indent = self.levels.last().map_or(0, |l| l.3);
        let marker = if item.ordered {
            format!("{next}. ")
        } else {
            "- ".into()
        };
        self.levels
            .push((item.id, item.ordered, next, indent + marker.len()));
        md.push_str(&" ".repeat(indent));
        md.push_str(&marker);
        md.push_str(text);
        md.push('\n');
    }

    pub(super) fn finish(&mut self, md: &mut String) {
        if !self.levels.is_empty() {
            self.levels.clear();
            md.push('\n');
        }
    }
}
