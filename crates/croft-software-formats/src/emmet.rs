//! Emmet abbreviation expansion (#352's `vscode.emmet` gap).
//!
//! VS Code ships Emmet in the box, and it is the single biggest reason
//! writing HTML there feels different from writing it in a plain editor:
//! `ul>li.item*3` becomes a three-item list in one keystroke. nvim and Zed
//! both reach for it through plugins for the same reason.
//!
//! This is the abbreviation subset that covers ordinary markup authoring —
//! nesting, siblings, climbing up (`^`, #1640), grouping, repetition,
//! numbering, ids, classes, attributes and text. Deliberately absent:
//!
//! * CSS abbreviations (`m10-20`). They are a separate feature that happens
//!   to share a keystroke.
//!
//! Emmet's HTML aliases (`input:email`, `btn:s`, `link:css`, ...) and lorem
//! ipsum (`lorem`, `lorem5`) are in (#1230): a form is mostly typed inputs,
//! and a colon name that is no alias would otherwise become a made-up tag.
//!
//! So are the document snippets (#1550): `!` and `html:5` write the HTML5
//! page skeleton, `doc` its `<html>` element and `!!!` the doctype.
//!
//! An abbreviation that does not parse expands to nothing, so the chord is
//! inert on prose rather than mangling it.

/// HTML elements that never take a closing tag. Emmet's `html` profile
/// writes them bare (`<br>`), not self-closed, and so does this.
const VOID_ELEMENTS: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source",
    "track", "wbr",
];

/// A repetition cap. `div*10000` is a typo far more often than it is a
/// request, and expanding it would hang the editor building a string no one
/// asked for.
const MAX_REPEAT: usize = 1000;

/// A cap on the elements one expansion renders. `MAX_REPEAT` bounds each
/// node, not their product: nested, `div*1000>span*1000` would still render
/// a million elements.
const MAX_ELEMENTS: usize = 100_000;

/// The markup dialect an expansion is written in. The three differ only in
/// how a void element closes and in JSX's attribute spellings; everything
/// else is shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// `<img>` — HTML5 void elements take no closing slash.
    Html,
    /// `<img/>` — XML has no void elements, so an unclosed one is malformed.
    Xml,
    /// `<img />` with `className` — JSX rejects an unclosed tag outright.
    Jsx,
}

/// One element in a parsed abbreviation.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Node {
    /// Empty when the abbreviation left it implicit (`.foo`), which the
    /// renderer resolves from the parent.
    name: String,
    id: Option<String>,
    classes: Vec<String>,
    attrs: Vec<(String, String)>,
    text: Option<String>,
    repeat: usize,
    children: Vec<Node>,
    /// A `(...)` group: contributes its children and no tag of its own.
    group: bool,
    /// Lorem ipsum (#1230): `text` on a line of its own, with no tag.
    bare_text: bool,
    /// Wrap with Abbreviation (#1557): lines this element holds, one level
    /// in, in place of children.
    wrapped: Option<Vec<String>>,
    /// Wrap with Abbreviation's `li*` (#1557): repetition `i` holds line
    /// `i` as its text.
    per_line: Option<Vec<String>>,
}

/// One alias: the colon name, the tag it stands for, and that tag's attributes.
type Alias = (
    &'static str,
    &'static str,
    &'static [(&'static str, &'static str)],
);

/// Emmet's HTML aliases (#1230): a colon name, the tag it stands for, and
/// that tag's attributes. An empty value is written as `name=""`, as Emmet
/// writes it, for the author to fill in.
const ALIASES: &[Alias] = &[
    ("input:hidden", "input", &[("type", "hidden"), ("name", "")]),
    ("input:h", "input", &[("type", "hidden"), ("name", "")]),
    (
        "input:text",
        "input",
        &[("type", "text"), ("name", ""), ("id", "")],
    ),
    (
        "input:t",
        "input",
        &[("type", "text"), ("name", ""), ("id", "")],
    ),
    (
        "input:search",
        "input",
        &[("type", "search"), ("name", ""), ("id", "")],
    ),
    (
        "input:email",
        "input",
        &[("type", "email"), ("name", ""), ("id", "")],
    ),
    (
        "input:url",
        "input",
        &[("type", "url"), ("name", ""), ("id", "")],
    ),
    (
        "input:password",
        "input",
        &[("type", "password"), ("name", ""), ("id", "")],
    ),
    (
        "input:p",
        "input",
        &[("type", "password"), ("name", ""), ("id", "")],
    ),
    (
        "input:datetime",
        "input",
        &[("type", "datetime"), ("name", ""), ("id", "")],
    ),
    (
        "input:date",
        "input",
        &[("type", "date"), ("name", ""), ("id", "")],
    ),
    (
        "input:datetime-local",
        "input",
        &[("type", "datetime-local"), ("name", ""), ("id", "")],
    ),
    (
        "input:month",
        "input",
        &[("type", "month"), ("name", ""), ("id", "")],
    ),
    (
        "input:week",
        "input",
        &[("type", "week"), ("name", ""), ("id", "")],
    ),
    (
        "input:time",
        "input",
        &[("type", "time"), ("name", ""), ("id", "")],
    ),
    (
        "input:tel",
        "input",
        &[("type", "tel"), ("name", ""), ("id", "")],
    ),
    (
        "input:number",
        "input",
        &[("type", "number"), ("name", ""), ("id", "")],
    ),
    (
        "input:color",
        "input",
        &[("type", "color"), ("name", ""), ("id", "")],
    ),
    (
        "input:checkbox",
        "input",
        &[("type", "checkbox"), ("name", ""), ("id", "")],
    ),
    (
        "input:c",
        "input",
        &[("type", "checkbox"), ("name", ""), ("id", "")],
    ),
    (
        "input:radio",
        "input",
        &[("type", "radio"), ("name", ""), ("id", "")],
    ),
    (
        "input:r",
        "input",
        &[("type", "radio"), ("name", ""), ("id", "")],
    ),
    (
        "input:range",
        "input",
        &[("type", "range"), ("name", ""), ("id", "")],
    ),
    (
        "input:file",
        "input",
        &[("type", "file"), ("name", ""), ("id", "")],
    ),
    (
        "input:f",
        "input",
        &[("type", "file"), ("name", ""), ("id", "")],
    ),
    (
        "input:submit",
        "input",
        &[("type", "submit"), ("value", "")],
    ),
    ("input:s", "input", &[("type", "submit"), ("value", "")]),
    (
        "input:image",
        "input",
        &[("type", "image"), ("src", ""), ("alt", "")],
    ),
    (
        "input:i",
        "input",
        &[("type", "image"), ("src", ""), ("alt", "")],
    ),
    (
        "input:button",
        "input",
        &[("type", "button"), ("value", "")],
    ),
    ("input:b", "input", &[("type", "button"), ("value", "")]),
    ("input:reset", "input", &[("type", "reset"), ("value", "")]),
    ("btn:s", "button", &[("type", "submit")]),
    ("btn:r", "button", &[("type", "reset")]),
    ("btn:d", "button", &[("disabled", "")]),
    ("button:s", "button", &[("type", "submit")]),
    ("button:submit", "button", &[("type", "submit")]),
    ("button:r", "button", &[("type", "reset")]),
    ("button:reset", "button", &[("type", "reset")]),
    ("button:d", "button", &[("disabled", "")]),
    ("button:disabled", "button", &[("disabled", "")]),
    ("a:link", "a", &[("href", "http://")]),
    ("a:mail", "a", &[("href", "mailto:")]),
    ("a:tel", "a", &[("href", "tel:+")]),
    (
        "link:css",
        "link",
        &[("rel", "stylesheet"), ("href", "style.css")],
    ),
    (
        "link:favicon",
        "link",
        &[
            ("rel", "shortcut icon"),
            ("type", "image/x-icon"),
            ("href", "favicon.ico"),
        ],
    ),
    ("script:src", "script", &[("src", "")]),
    ("form:get", "form", &[("action", ""), ("method", "get")]),
    ("form:post", "form", &[("action", ""), ("method", "post")]),
    ("meta:utf", "meta", &[("charset", "UTF-8")]),
    (
        "meta:vp",
        "meta",
        &[
            ("name", "viewport"),
            ("content", "width=device-width, initial-scale=1.0"),
        ],
    ),
];

fn alias(name: &str) -> Option<&'static Alias> {
    ALIASES.iter().find(|(n, _, _)| *n == name)
}

/// The standard lorem ipsum opening, cycled for longer runs.
const LOREM: &[&str] = &[
    "lorem",
    "ipsum",
    "dolor",
    "sit",
    "amet",
    "consectetur",
    "adipisicing",
    "elit",
    "sed",
    "do",
    "eiusmod",
    "tempor",
    "incididunt",
    "ut",
    "labore",
    "et",
    "dolore",
    "magna",
    "aliqua",
    "ut",
    "enim",
    "ad",
    "minim",
    "veniam",
    "quis",
    "nostrud",
    "exercitation",
    "ullamco",
    "laboris",
    "nisi",
];

/// How many words `lorem`, `loremN`, `lipsum` or `lipsumN` asks for: 30
/// without a count, as in Emmet. `None` for any other word, and for a zero
/// or absurd count.
fn lorem_words(name: &str) -> Option<usize> {
    let rest = name
        .strip_prefix("lorem")
        .or_else(|| name.strip_prefix("lipsum"))?;
    if rest.is_empty() {
        return Some(30);
    }
    if !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok().filter(|n| (1..=MAX_REPEAT).contains(n))
}

/// `n` words of lorem ipsum as one sentence: capitalised, full stop.
fn lorem_text(n: usize) -> String {
    let words: Vec<&str> = LOREM.iter().copied().cycle().take(n).collect();
    let mut text = words.join(" ");
    if let Some(first) = text.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    text.push('.');
    text
}

/// Resolve aliases and lorem in `nodes` for `profile` (#1230). In HTML and
/// JSX a colon name must be an alias, or the abbreviation is refused
/// rather than written as a made-up tag; XML keeps namespaced names.
fn resolve(nodes: &mut [Node], profile: Profile) -> Option<()> {
    for node in nodes.iter_mut() {
        resolve(&mut node.children, profile)?;
        if node.group {
            continue;
        }
        if let Some(n) = lorem_words(&node.name)
            && node.is_lone_word()
        {
            node.name.clear();
            node.text = Some(lorem_text(n));
            node.bare_text = true;
            continue;
        }
        if profile == Profile::Xml || !node.name.contains(':') {
            continue;
        }
        let (_, tag, defaults) = alias(&node.name)?;
        node.name = tag.to_string();
        let mut attrs: Vec<(String, String)> = defaults
            .iter()
            .filter(|(k, _)| !(*k == "id" && node.id.is_some()))
            .filter(|(k, _)| !(*k == "class" && !node.classes.is_empty()))
            .map(|(k, v)| match node.attrs.iter().position(|(a, _)| a == k) {
                Some(i) => node.attrs.remove(i),
                None => (k.to_string(), v.to_string()),
            })
            .collect();
        attrs.append(&mut node.attrs);
        node.attrs = attrs;
    }
    // A lone lorem child is its parent's text, as `p>lorem5` writes
    // `<p>Lorem ipsum dolor sit amet.</p>` on one line.
    for node in nodes.iter_mut() {
        if node.text.is_none()
            && node.children.len() == 1
            && node.children[0].bare_text
            && node.children[0].repeat == 1
        {
            node.text = node.children.pop().and_then(|c| c.text);
        }
    }
    Some(())
}

/// The expansion of `abbr`, indented one level per depth with `indent`, or
/// `None` when `abbr` is not an abbreviation.
///
/// The returned offset is where the caret belongs: the first empty element's
/// content position, which is where typing continues. It is a byte offset
/// into the returned string.
pub fn expand(abbr: &str, indent: &str, profile: Profile) -> Option<(String, usize)> {
    if profile == Profile::Html
        && let Some(page) = document_snippet(abbr, indent)
    {
        return Some(page);
    }
    let mut nodes = parse(abbr)?;
    // An alias on its own is HTML; XML reads the word as a namespaced tag,
    // which a bare word is not allowed to be.
    if profile == Profile::Xml
        && nodes.len() == 1
        && nodes[0].is_lone_word()
        && alias(&nodes[0].name).is_some()
    {
        return None;
    }
    resolve(&mut nodes, profile)?;
    if element_count(&nodes) > MAX_ELEMENTS {
        return None;
    }
    let mut r = Renderer {
        indent,
        profile,
        out: String::new(),
        caret: None,
    };
    r.render_all(&nodes, None, 0, Counter::FIRST)?;
    if r.out.is_empty() {
        return None;
    }
    // With no empty element the caret goes to the end of the last line, not
    // past its newline: the editor drops that newline when it splices the
    // expansion in.
    let caret = r.caret.unwrap_or(r.out.len() - 1);
    Some((r.out, caret))
}

/// Emmet's document snippets (#1550), written out whole rather than parsed:
/// they are a page, not an element, and Emmet itself formats them with
/// `<head>` and `<body>` flush against `<html>`. `!` and `html:5` are the
/// HTML5 skeleton, `doc` the same without the doctype, `!!!` the doctype
/// alone. The caret goes on an indented line inside `<body>`, as VS Code
/// leaves it.
fn document_snippet(abbr: &str, indent: &str) -> Option<(String, usize)> {
    const DOCTYPE: &str = "<!DOCTYPE html>\n";
    let doctype = match abbr {
        "!" | "html:5" => true,
        "doc" => false,
        "!!!" => return Some((DOCTYPE.to_string(), DOCTYPE.len() - 1)),
        _ => return None,
    };
    let mut out = String::new();
    if doctype {
        out.push_str(DOCTYPE);
    }
    out.push_str("<html lang=\"en\">\n<head>\n");
    for line in [
        "<meta charset=\"UTF-8\">",
        "<meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">",
        "<title>Document</title>",
    ] {
        out.push_str(indent);
        out.push_str(line);
        out.push('\n');
    }
    out.push_str("</head>\n<body>\n");
    out.push_str(indent);
    let caret = out.len();
    out.push_str("\n</body>\n</html>\n");
    Some((out, caret))
}

/// How many elements `nodes` renders, saturating rather than overflowing on
/// an absurd product of repeats.
fn element_count(nodes: &[Node]) -> usize {
    nodes.iter().fold(0usize, |acc, n| {
        let own = usize::from(!n.group).saturating_add(element_count(&n.children));
        acc.saturating_add(n.repeat.saturating_mul(own))
    })
}

/// The abbreviation immediately left of `col` (a char index) in `line`, as a
/// char range. Returns `None` when there is nothing expandable there.
///
/// The scan stops at whitespace and at `<` and `>`, so an abbreviation typed
/// after existing markup on the same line is found without dragging the tag
/// before it into the expansion.
pub fn abbreviation_before(line: &str, col: usize) -> Option<(usize, String)> {
    let chars: Vec<char> = line.chars().collect();
    let end = col.min(chars.len());
    let mut start = end;
    // Brackets and braces may hold spaces (`a[title="Go home"]`,
    // `li{Item 1}`), which would otherwise end the scan.
    let mut depth = 0usize;
    while start > 0 {
        let c = chars[start - 1];
        match c {
            ']' | '}' => depth += 1,
            '[' | '{' => depth = depth.saturating_sub(1),
            _ if depth > 0 => {}
            _ if !is_abbr_char(c) => break,
            _ => {}
        }
        start -= 1;
    }
    // A `>` that closes a literal tag is markup, not the child operator, so
    // an abbreviation typed straight after `<div>` starts after it.
    start = start.max(last_tag_end(&chars[..end]));
    if start >= end {
        return None;
    }
    let abbr: String = chars[start..end].iter().collect();
    Some((start, abbr))
}

/// The index just past the last `>` that closes a literal `<...>` tag.
fn last_tag_end(chars: &[char]) -> usize {
    let mut in_tag = false;
    let mut out = 0;
    for (i, &c) in chars.iter().enumerate() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out = i + 1;
            }
            _ => {}
        }
    }
    out
}

fn is_abbr_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '.' | '#'
                | '>'
                | '+'
                | '*'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '='
                | '-'
                | '_'
                | '"'
                | '\''
                | '$'
                | ':'
                | '/'
                | '@'
                | '!'
                | '?'
                | '&'
                | ','
                | '^'
        )
}

/// The HTML element names a one-word abbreviation is allowed to be. Emmet
/// will happily turn any word into a tag, which is right in an editor where
/// expansion is an explicit keystroke on a known abbreviation — but croft's
/// chord can land on ordinary prose in an HTML buffer, and turning the last
/// word of a sentence into `<fox></fox>` is never what was meant. A word
/// carrying any other syntax (`.class`, `*3`, `[attr]`, `>child`) is
/// unambiguous and needs no list; only the bare word is checked.
///
/// Hyphenated names pass regardless: a `-` is the custom-element convention,
/// so `my-widget` is as intentional as `div`.
const KNOWN_TAGS: &[&str] = &[
    "a",
    "abbr",
    "address",
    "area",
    "article",
    "aside",
    "audio",
    "b",
    "base",
    "bdi",
    "bdo",
    "blockquote",
    "body",
    "br",
    "button",
    "canvas",
    "caption",
    "cite",
    "code",
    "col",
    "colgroup",
    "data",
    "datalist",
    "dd",
    "del",
    "details",
    "dfn",
    "dialog",
    "div",
    "dl",
    "dt",
    "em",
    "embed",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "i",
    "iframe",
    "img",
    "input",
    "ins",
    "kbd",
    "label",
    "legend",
    "li",
    "link",
    "main",
    "map",
    "mark",
    "menu",
    "meta",
    "meter",
    "nav",
    "noscript",
    "object",
    "ol",
    "optgroup",
    "option",
    "output",
    "p",
    "param",
    "picture",
    "pre",
    "progress",
    "q",
    "rp",
    "rt",
    "ruby",
    "s",
    "samp",
    "script",
    "search",
    "section",
    "select",
    "slot",
    "small",
    "source",
    "span",
    "strong",
    "style",
    "sub",
    "summary",
    "sup",
    "table",
    "tbody",
    "td",
    "template",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "time",
    "title",
    "tr",
    "track",
    "u",
    "ul",
    "var",
    "video",
    "wbr",
];

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

struct Parser<'a> {
    src: &'a [char],
    pos: usize,
    /// Levels a `^` run still has to climb (#1640): set where the run is
    /// read, spent one per child list on the way back up.
    climb: usize,
    /// A `^` read where there was no child list to climb out of (`x^2`).
    /// Emmet reads it as `+`, but that shape is far likelier to be math in
    /// prose, so the abbreviation is left alone.
    stray_caret: bool,
}

fn parse(abbr: &str) -> Option<Vec<Node>> {
    let chars: Vec<char> = abbr.trim().chars().collect();
    if chars.is_empty() {
        return None;
    }
    let mut p = Parser {
        src: &chars,
        pos: 0,
        climb: 0,
        stray_caret: false,
    };
    let nodes = p.sequence(true)?;
    if p.pos != p.src.len() || p.stray_caret {
        return None;
    }
    // Reject the degenerate parse that prose reaches: a single nameless,
    // classless, attribute-less node is not an abbreviation, it is a stray
    // punctuation character.
    if nodes.len() == 1 && nodes[0].is_bare() {
        return None;
    }
    if nodes.len() == 1 && nodes[0].is_lone_word() {
        let name = nodes[0].name.as_str();
        if !name.contains('-')
            && !KNOWN_TAGS.contains(&name)
            && alias(name).is_none()
            && lorem_words(name).is_none()
        {
            return None;
        }
    }
    Some(nodes)
}

impl Node {
    /// A name and nothing else — the one shape that is ambiguous with an
    /// ordinary English word.
    fn is_lone_word(&self) -> bool {
        self.repeat == 1
            && !self.group
            && self.id.is_none()
            && self.classes.is_empty()
            && self.attrs.is_empty()
            && self.text.is_none()
            && self.children.is_empty()
    }

    /// `{text}` with no tag, id, class or attribute: emitted as bare text,
    /// never wrapped in the parent's implicit tag (#1197).
    fn is_text_only(&self) -> bool {
        !self.group
            && self.name.is_empty()
            && self.id.is_none()
            && self.classes.is_empty()
            && self.attrs.is_empty()
            && self.text.is_some()
            && self.children.is_empty()
    }

    fn is_bare(&self) -> bool {
        self.name.is_empty()
            && self.id.is_none()
            && self.classes.is_empty()
            && self.attrs.is_empty()
            && self.text.is_none()
            && self.children.is_empty()
    }
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.src.get(self.pos).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// `item (('+' | '^'+) item)*` — siblings, right-associative so that a
    /// `>` inside a later item keeps its own subtree.
    ///
    /// A run of `^` climbs out of this child list and as many more as it has
    /// carets (#1640): `a>b^c` is `a>b` then `c`. A `root` list (the whole
    /// abbreviation, or the inside of a `(...)` group) is as high as a climb
    /// goes, so extra carets stop there, as in Emmet.
    fn sequence(&mut self, root: bool) -> Option<Vec<Node>> {
        let mut out = Vec::new();
        loop {
            out.push(self.item()?);
            if self.climb > 0 {
                // A child list below just climbed out into this one.
                self.climb -= 1;
                if self.climb == 0 || root {
                    self.climb = 0;
                    continue;
                }
                return Some(out);
            }
            if self.eat('+') {
                continue;
            }
            let mut carets = 0;
            while self.eat('^') {
                carets += 1;
            }
            if carets == 0 {
                return Some(out);
            }
            if root {
                self.stray_caret = true;
                continue;
            }
            self.climb = carets;
            return Some(out);
        }
    }

    /// `(atom | '(' sequence ')') multiplier? ('>' sequence)?`
    fn item(&mut self) -> Option<Node> {
        let mut node = if self.eat('(') {
            let inner = self.sequence(true)?;
            if !self.eat(')') {
                return None;
            }
            Node {
                group: true,
                children: inner,
                repeat: 1,
                ..Node::default()
            }
        } else {
            self.atom()?
        };
        if self.eat('*') {
            node.repeat = self.number()?;
            if node.repeat == 0 || node.repeat > MAX_REPEAT {
                return None;
            }
            // Emmet takes an element's `#id`, `.class`, `[attrs]` and
            // `{text}` on either side of the multiplier: `li*3{Item $}` is
            // `li{Item $}*3` (#1197). A group has no tag to put them on.
            if !node.group {
                self.suffixes(&mut node)?;
            }
        }
        if self.eat('>') {
            let kids = self.sequence(false)?;
            if node.group {
                // `(a+b)>c` would have to distribute c over both, which
                // Emmet does not do either.
                return None;
            }
            node.children = kids;
        }
        Some(node)
    }

    fn number(&mut self) -> Option<usize> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if start == self.pos {
            return None;
        }
        self.src[start..self.pos]
            .iter()
            .collect::<String>()
            .parse()
            .ok()
    }

    /// `name? ('#'id | '.'class | '['attrs']' | '{'text'}')*`
    fn atom(&mut self) -> Option<Node> {
        let mut node = Node {
            repeat: 1,
            ..Node::default()
        };
        node.name = self.ident();
        self.suffixes(&mut node)?;
        if node.is_bare() {
            return None;
        }
        Some(node)
    }

    /// `('#'id | '.'class | '['attrs']' | '{'text'}')*` onto `node`.
    fn suffixes(&mut self, node: &mut Node) -> Option<()> {
        loop {
            match self.peek() {
                Some('#') => {
                    self.pos += 1;
                    let v = self.ident();
                    if v.is_empty() {
                        return None;
                    }
                    node.id = Some(v);
                }
                Some('.') => {
                    self.pos += 1;
                    let v = self.ident();
                    if v.is_empty() {
                        return None;
                    }
                    node.classes.push(v);
                }
                Some('[') => {
                    self.pos += 1;
                    // `a[href=x][title=y]` keeps both groups.
                    let attrs = self.attrs()?;
                    node.attrs.extend(attrs);
                }
                Some('{') => {
                    self.pos += 1;
                    node.text = Some(self.text()?);
                }
                _ => return Some(()),
            }
        }
    }

    /// A tag / class / id name. `$` is kept so the renderer can substitute
    /// the repetition index.
    fn ident(&mut self) -> String {
        let start = self.pos;
        while self.peek().is_some_and(|c| {
            c.is_ascii_alphanumeric()
                || matches!(c, '-' | '_' | '$' | ':' | '!')
                // A numbering modifier, `$@-` or `$@3` (#1108).
                || (c == '@' && self.pos > start && self.src[self.pos - 1] == '$')
        }) {
            self.pos += 1;
        }
        self.src[start..self.pos].iter().collect()
    }

    /// `[a=1 b="two" c]` — space separated, values optionally quoted.
    fn attrs(&mut self) -> Option<Vec<(String, String)>> {
        let mut out = Vec::new();
        loop {
            while self.eat(' ') {}
            if self.eat(']') {
                return Some(out);
            }
            let name = self.ident();
            if name.is_empty() {
                return None;
            }
            let value = if self.eat('=') {
                match self.peek() {
                    Some(q @ ('"' | '\'')) => {
                        self.pos += 1;
                        let start = self.pos;
                        while self.peek().is_some_and(|c| c != q) {
                            self.pos += 1;
                        }
                        let v: String = self.src[start..self.pos].iter().collect();
                        if !self.eat(q) {
                            return None;
                        }
                        v
                    }
                    _ => {
                        let start = self.pos;
                        while self.peek().is_some_and(|c| c != ' ' && c != ']') {
                            self.pos += 1;
                        }
                        self.src[start..self.pos].iter().collect()
                    }
                }
            } else {
                String::new()
            };
            out.push((name, value));
        }
    }

    /// `{...}`, which may hold anything but the closing brace.
    fn text(&mut self) -> Option<String> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c != '}') {
            self.pos += 1;
        }
        let t: String = self.src[start..self.pos].iter().collect();
        if !self.eat('}') {
            return None;
        }
        Some(t)
    }
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------
// Editing existing markup (#1557): Wrap with Abbreviation, Remove Tag,
// Update Tag, Go to Matching Pair and Balance, VS Code's Emmet commands for
// markup already written.

/// What Wrap with Abbreviation puts in the abbreviation's innermost element.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrapContent<'a> {
    /// Whole lines, already without their shared indentation: they go one
    /// level inside the element, each on its own line.
    Lines(&'a [String]),
    /// Part of one line: it becomes the element's text, on the same line.
    Inline(&'a str),
}

/// `abbr` expanded around `content` (#1557), VS Code's Emmet: Wrap with
/// Abbreviation. The content goes in the abbreviation's innermost last
/// element, so `nav.menu` around a `<ul>` gives a `<nav class="menu">`
/// holding it, one level in. A bare `*` repeats that element once per
/// line, each holding its line as text, so `ul>li*` around three lines
/// gives three `li`. Lines are indented with `indent` per level and the
/// result ends in a newline. `None` when `abbr` is not an abbreviation or
/// its innermost element can hold nothing (`img`).
pub fn wrap(
    abbr: &str,
    content: WrapContent<'_>,
    indent: &str,
    profile: Profile,
) -> Option<String> {
    let lines: Vec<String> = match content {
        WrapContent::Lines(lines) => lines.to_vec(),
        WrapContent::Inline(text) => vec![text.to_string()],
    };
    // `li*` names no count: it is one repetition per line.
    let chars: Vec<char> = abbr.trim().chars().collect();
    let mut spelled = String::new();
    let mut per_line = false;
    // A `*` inside `[...]`, `{...}` or quotes is literal text, not the
    // repetition operator.
    let mut quote: Option<char> = None;
    let mut depth = 0usize;
    for (i, &c) in chars.iter().enumerate() {
        spelled.push(c);
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') if depth > 0 => quote = Some(c),
            (None, '[' | '{') => depth += 1,
            (None, ']' | '}') => depth = depth.saturating_sub(1),
            _ => {}
        }
        if quote.is_none()
            && depth == 0
            && c == '*'
            && !chars.get(i + 1).is_some_and(char::is_ascii_digit)
        {
            spelled.push_str(&lines.len().max(1).to_string());
            per_line = true;
        }
    }
    let chars: Vec<char> = spelled.chars().collect();
    let mut p = Parser {
        src: &chars,
        pos: 0,
        climb: 0,
        stray_caret: false,
    };
    // Not `parse`: a lone word is refused there only because, typed in
    // prose, it is more likely a word than a tag. Here it was asked for,
    // so a stray `^` is read as `+`, as Emmet does, not taken for math.
    let mut nodes = p.sequence(true)?;
    if p.pos != p.src.len() || (nodes.len() == 1 && nodes[0].is_bare()) {
        return None;
    }
    resolve(&mut nodes, profile)?;
    if element_count(&nodes) > MAX_ELEMENTS {
        return None;
    }
    let target = innermost_last(&mut nodes)?;
    // A void element (`img`, `br`) holds nothing, so it wraps nothing.
    if target.is_text_only()
        || target.bare_text
        || VOID_ELEMENTS.contains(&target.name.to_ascii_lowercase().as_str())
    {
        return None;
    }
    match content {
        WrapContent::Inline(text) => target.text = Some(text.to_string()),
        WrapContent::Lines(_) if per_line && target.repeat == lines.len().max(1) => {
            target.per_line = Some(lines.iter().map(|l| l.trim().to_string()).collect());
        }
        WrapContent::Lines(_) => target.wrapped = Some(lines),
    }
    let mut r = Renderer {
        indent,
        profile,
        out: String::new(),
        caret: None,
    };
    r.render_all(&nodes, None, 0, Counter::FIRST)?;
    (!r.out.is_empty()).then_some(r.out)
}

/// The element the wrapped content goes in: the last one, at the deepest
/// level, as Emmet places it.
fn innermost_last(nodes: &mut [Node]) -> Option<&mut Node> {
    let last = nodes.last_mut()?;
    if !last.children.is_empty() {
        return innermost_last(&mut last.children);
    }
    (!last.group).then_some(last)
}

/// One element of existing markup, by byte range: its opening tag and,
/// unless it closes itself (`<br>`, `<img/>`), its closing tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    pub name: String,
    pub open: std::ops::Range<usize>,
    pub close: Option<std::ops::Range<usize>>,
}

impl Element {
    /// From the start of its opening tag to the end of its closing one.
    pub fn outer(&self) -> std::ops::Range<usize> {
        self.open.start..self.close.as_ref().map_or(self.open.end, |c| c.end)
    }

    /// Between its tags; empty for an element that closes itself.
    pub fn inner(&self) -> std::ops::Range<usize> {
        self.open.end..self.close.as_ref().map_or(self.open.end, |c| c.start)
    }
}

/// Every element of `text`, its tags paired, in document order of their
/// opening tags. Comments, `<!doctype>`, `<?xml?>`, quoted attribute values
/// and JSX `{...}` attributes are skipped, the bodies of `<script>` and
/// `<style>` are not read as markup, and HTML's void elements need no
/// closing tag, though one given a closing tag (as XML may) is paired. A closing tag with no opening one is ignored, and an
/// opening tag never closed is left out.
pub fn elements(text: &str) -> Vec<Element> {
    let b = text.as_bytes();
    let mut out: Vec<Element> = Vec::new();
    let mut open: Vec<(String, std::ops::Range<usize>)> = Vec::new();
    let mut i = 0;
    while let Some(off) = text[i..].find('<') {
        let start = i + off;
        let rest = &text[start..];
        if rest.starts_with("<!--") {
            i = rest.find("-->").map_or(text.len(), |e| start + e + 3);
            continue;
        }
        if rest.starts_with("<!") || rest.starts_with("<?") {
            i = rest.find('>').map_or(text.len(), |e| start + e + 1);
            continue;
        }
        let closing = rest.starts_with("</");
        let name_at = start + if closing { 2 } else { 1 };
        let name_len = text[name_at..]
            .find(|c: char| !(c.is_alphanumeric() || matches!(c, '-' | '_' | ':' | '.')))
            .unwrap_or(text.len() - name_at);
        if name_len == 0 || !b[name_at].is_ascii_alphabetic() {
            i = start + 1;
            continue;
        }
        let name = text[name_at..name_at + name_len].to_string();
        let Some(end) = tag_end(text, name_at + name_len) else {
            break;
        };
        if closing {
            if let Some(at) = open
                .iter()
                .rposition(|(n, _)| n.eq_ignore_ascii_case(&name))
            {
                // Elements left open inside this one never closed; they
                // are dropped, not matched with a later stray tag.
                open.truncate(at + 1);
                let (name, range) = open.pop().expect("found above");
                out.push(Element {
                    name,
                    open: range,
                    close: Some(start..end),
                });
            } else if let Some(void) = out
                .iter_mut()
                .filter(|e| {
                    e.close.is_none()
                        && e.name.eq_ignore_ascii_case(&name)
                        && !text[..e.open.end - 1].ends_with('/')
                })
                .max_by_key(|e| e.open.start)
                .filter(|e| open.last().is_none_or(|(_, r)| r.start < e.open.start))
            {
                // An HTML void name given a closing tag (`<input>v</input>`,
                // as XML allows) is an ordinary element after all.
                void.close = Some(start..end);
            }
            i = end;
            continue;
        }
        let self_closing = text[..end - 1].ends_with('/')
            || VOID_ELEMENTS.contains(&name.to_ascii_lowercase().as_str());
        if self_closing {
            out.push(Element {
                name,
                open: start..end,
                close: None,
            });
            i = end;
            continue;
        }
        let raw = ["script", "style"]
            .iter()
            .any(|r| name.eq_ignore_ascii_case(r));
        open.push((name.clone(), start..end));
        i = end;
        if raw {
            let needle = format!("</{}", name.to_ascii_lowercase());
            i = text[end..]
                .to_ascii_lowercase()
                .find(&needle)
                .map_or(text.len(), |e| end + e);
        }
    }
    out.sort_by_key(|e| e.open.start);
    out
}

/// The byte after the `>` that ends the tag whose name ends at `from`,
/// stepping over quoted values and `{...}` expressions.
fn tag_end(text: &str, from: usize) -> Option<usize> {
    let mut quote: Option<char> = None;
    let mut braces = 0usize;
    for (off, c) in text[from..].char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') if braces == 0 => quote = Some(c),
            (None, '{') => braces += 1,
            (None, '}') => braces = braces.saturating_sub(1),
            (None, '>') if braces == 0 => return Some(from + off + 1),
            (None, '<') if braces == 0 => return None,
            _ => {}
        }
    }
    None
}

/// The innermost element of `text` whose span holds byte `at`.
pub fn enclosing(text: &str, at: usize) -> Option<Element> {
    elements(text)
        .into_iter()
        .filter(|e| e.outer().contains(&at))
        .min_by_key(|e| e.outer().len())
}

/// Go to Matching Pair (#1557): from inside an opening tag, the start of
/// its closing tag, and back. `None` off a tag, or on one that closes
/// itself.
pub fn matching_tag(text: &str, at: usize) -> Option<usize> {
    elements(text).into_iter().find_map(|e| {
        let close = e.close?;
        if e.open.contains(&at) {
            Some(close.start)
        } else if close.contains(&at) {
            Some(e.open.start)
        } else {
            None
        }
    })
}

/// `range` without the whitespace at either end.
fn trimmed(text: &str, range: std::ops::Range<usize>) -> std::ops::Range<usize> {
    let s = &text[range.clone()];
    let start = range.start + (s.len() - s.trim_start().len());
    let end = range.end - (s.len() - s.trim_end().len());
    start..end.max(start)
}

/// Balance outward (#1557): the smallest of the enclosing elements'
/// contents and whole spans that holds `sel` and is larger than it, so
/// repeating it grows the selection one step: the element's content, then
/// the element, then its parent's content.
pub fn balance_out(text: &str, sel: std::ops::Range<usize>) -> Option<std::ops::Range<usize>> {
    elements(text)
        .into_iter()
        .flat_map(|e| {
            let inner = trimmed(text, e.inner());
            [inner, e.outer()]
        })
        .filter(|r| r.start <= sel.start && sel.end <= r.end && *r != sel)
        .min_by_key(|r| r.len())
}

/// Balance inward (#1557): back down a step: from a whole element to its
/// content, and from content to the first element inside it.
pub fn balance_in(text: &str, sel: std::ops::Range<usize>) -> Option<std::ops::Range<usize>> {
    let all = elements(text);
    if let Some(e) = all.iter().find(|e| e.outer() == sel && e.close.is_some()) {
        let inner = trimmed(text, e.inner());
        if !inner.is_empty() {
            return Some(inner);
        }
    }
    all.iter()
        .map(Element::outer)
        .filter(|r| sel.start <= r.start && r.end <= sel.end && *r != sel)
        .min_by_key(|r| r.start)
}

/// The byte range of `text`'s line holding `at`, with its line break.
fn line_span(text: &str, at: usize) -> std::ops::Range<usize> {
    let start = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let end = text[at..].find('\n').map_or(text.len(), |i| at + i + 1);
    start..end
}

/// Whether `range` is all its line holds but whitespace.
fn alone_on_line(text: &str, range: &std::ops::Range<usize>) -> bool {
    let line = line_span(text, range.start);
    line.end >= range.end
        && text[line.start..range.start].trim().is_empty()
        && text[range.end..line.end].trim().is_empty()
}

/// `line` one `indent` shallower: that unit, or as much leading whitespace
/// as it has up to its width.
fn dedent_line(line: &str, indent: &str) -> String {
    if let Some(rest) = line.strip_prefix(indent) {
        return rest.to_string();
    }
    let width = indent.chars().count().max(1);
    let lead = line
        .chars()
        .take(width)
        .take_while(|c| *c == ' ' || *c == '\t')
        .count();
    line.chars().skip(lead).collect()
}

/// Remove Tag (#1557): `text` without the tags of the element around byte
/// `at`, and where its opening tag was. A tag alone on its line takes its
/// line with it, and the content between two such tags moves out one
/// `indent` level, as VS Code leaves it.
pub fn remove_tag(text: &str, at: usize, indent: &str) -> Option<(String, usize)> {
    let e = enclosing(text, at)?;
    let Some(close) = e.close.clone() else {
        let span = if alone_on_line(text, &e.open) {
            line_span(text, e.open.start)
        } else {
            e.open.clone()
        };
        let mut out = String::with_capacity(text.len());
        out.push_str(&text[..span.start]);
        out.push_str(&text[span.end..]);
        return Some((out, span.start));
    };
    let block = alone_on_line(text, &e.open) && alone_on_line(text, &close);
    let mut out = String::with_capacity(text.len());
    if block {
        let first = line_span(text, e.open.start);
        let last = line_span(text, close.start);
        out.push_str(&text[..first.start]);
        for line in text[first.end..last.start].split_inclusive('\n') {
            out.push_str(&dedent_line(line, indent));
        }
        out.push_str(&text[last.end..]);
        // The caret on the first line that moved out, at its text.
        let moved = dedent_line(
            text[first.end..last.start].split('\n').next().unwrap_or(""),
            indent,
        );
        Some((out, first.start + (moved.len() - moved.trim_start().len())))
    } else {
        out.push_str(&text[..e.open.start]);
        out.push_str(&text[e.open.end..close.start]);
        out.push_str(&text[close.end..]);
        Some((out, e.open.start))
    }
}

/// Update Tag (#1557): `text` with the element around byte `at` renamed
/// to `name` in both its tags. `None` when `name` is not a tag name.
pub fn rename_tag(text: &str, at: usize, name: &str) -> Option<String> {
    let name = name.trim();
    let valid = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'));
    if !valid {
        return None;
    }
    let e = enclosing(text, at)?;
    let old = e.name.len();
    let mut out = text.to_string();
    // The closing tag first: it sits later, so the opening tag's offsets
    // still hold after it changes.
    if let Some(close) = &e.close {
        out.replace_range(close.start + 2..close.start + 2 + old, name);
    }
    out.replace_range(e.open.start + 1..e.open.start + 1 + old, name);
    Some(out)
}

// ---------------------------------------------------------------------------

/// The tag an implicit name resolves to, given its parent. `ul>.item` means
/// `li.item`, which is the whole reason the shorthand is worth having.
fn implicit_tag(parent: Option<&str>) -> &'static str {
    match parent {
        Some("ul" | "ol") => "li",
        Some("table" | "tbody" | "thead" | "tfoot") => "tr",
        Some("tr") => "td",
        Some("select" | "optgroup") => "option",
        Some("dl") => "dt",
        Some("map") => "area",
        _ => "div",
    }
}

/// Where an element sits in the repetition that numbers it: the `index`th
/// of `count` copies. `$@-` counts down from `count`, so `$` needs both.
#[derive(Clone, Copy)]
struct Counter {
    index: usize,
    count: usize,
}

impl Counter {
    /// An element outside any repetition: the first of one.
    const FIRST: Counter = Counter { index: 1, count: 1 };
}

struct Renderer<'a> {
    indent: &'a str,
    profile: Profile,
    out: String,
    /// Byte offset of the first empty element's content, recorded as it is
    /// rendered. Searching the output afterwards would mistake `></` inside
    /// text or an attribute value for an element boundary.
    caret: Option<usize>,
}

impl Renderer<'_> {
    /// `None` when the abbreviation asks for something markup cannot hold.
    fn render_all(
        &mut self,
        nodes: &[Node],
        parent: Option<&str>,
        depth: usize,
        inherited: Counter,
    ) -> Option<()> {
        for node in nodes {
            for i in 1..=node.repeat {
                // A node without its own repetition numbers from the nearest
                // repeated ancestor, so `li.item*3>a{Link $}` counts its links.
                let at = if node.repeat > 1 {
                    Counter {
                        index: i,
                        count: node.repeat,
                    }
                } else {
                    inherited
                };
                self.render(node, parent, depth, at)?;
            }
        }
        Some(())
    }

    fn render(
        &mut self,
        node: &Node,
        parent: Option<&str>,
        depth: usize,
        at: Counter,
    ) -> Option<()> {
        if node.group {
            return self.render_all(&node.children, parent, depth, at);
        }
        if node.bare_text {
            self.out.push_str(&self.indent.repeat(depth));
            self.out.push_str(node.text.as_deref().unwrap_or(""));
            self.out.push('\n');
            return Some(());
        }

        // A text node is its text on its own line, as Emmet lays out
        // `p>{Click }+a{here}+{ to continue}` (#1197).
        if node.is_text_only() {
            let text = number(node.text.as_deref().unwrap_or(""), at);
            self.out.push_str(&self.indent.repeat(depth));
            self.out.push_str(&text);
            self.out.push('\n');
            return Some(());
        }
        let name = if node.name.is_empty() {
            implicit_tag(parent).to_string()
        } else {
            number(&node.name, at)
        };
        let void = VOID_ELEMENTS.contains(&name.as_str());
        // A void element has nowhere to put content, so `img>span` would
        // silently lose the `span`.
        if void && (!node.children.is_empty() || node.text.is_some()) {
            return None;
        }
        let jsx = self.profile == Profile::Jsx;

        let pad = self.indent.repeat(depth);
        self.out.push_str(&pad);
        self.out.push('<');
        self.out.push_str(&name);
        // Emmet's HTML snippets give a link an empty `href` to fill in.
        if name == "a" && !node.attrs.iter().any(|(k, _)| k == "href") {
            self.out.push_str(" href=\"\"");
        }
        if let Some(id) = &node.id {
            self.out.push_str(&format!(" id=\"{}\"", number(id, at)));
        }
        if !node.classes.is_empty() {
            let classes: Vec<String> = node.classes.iter().map(|c| number(c, at)).collect();
            let key = if jsx { "className" } else { "class" };
            self.out
                .push_str(&format!(" {key}=\"{}\"", classes.join(" ")));
        }
        for (k, v) in &node.attrs {
            // A name numbers like a value does: `[data-$@-]` (#1108).
            let k = number(k, at);
            let k = match (jsx, k.as_str()) {
                (true, "class") => "className",
                (true, "for") => "htmlFor",
                _ => k.as_str(),
            };
            let v = number(v, at).replace('"', "&quot;");
            self.out.push_str(&format!(" {k}=\"{v}\""));
        }

        if void {
            self.out.push_str(match self.profile {
                Profile::Html => ">\n",
                Profile::Xml => "/>\n",
                Profile::Jsx => " />\n",
            });
            return Some(());
        }
        self.out.push('>');

        if let Some(lines) = &node.wrapped {
            self.out.push('\n');
            let inner = self.indent.repeat(depth + 1);
            for line in lines {
                if !line.is_empty() {
                    self.out.push_str(&inner);
                    self.out.push_str(line);
                }
                self.out.push('\n');
            }
            self.out.push_str(&pad);
        } else if !node.children.is_empty() {
            self.out.push('\n');
            self.render_all(&node.children, Some(&name), depth + 1, at)?;
            self.out.push_str(&pad);
        } else {
            let own = node
                .per_line
                .as_ref()
                .and_then(|lines| lines.get(at.index.saturating_sub(1)))
                .cloned();
            let text = own.or_else(|| node.text.as_deref().map(|t| number(t, at)));
            if text.as_deref().unwrap_or("").is_empty() && self.caret.is_none() {
                self.caret = Some(self.out.len());
            }
            if let Some(t) = text {
                self.out.push_str(&t);
            }
        }
        self.out.push_str(&format!("</{name}>\n"));
        Some(())
    }
}

/// Substitute `$` runs with the element's number, zero-padded to the run's
/// length: `item$` gives `item1`, `item$$$` gives `item001`. A `$` with no
/// repetition still numbers, because `div.item$` is `item1`. Emmet's
/// modifiers follow the run (#1108): `$@-` counts down, `$@N` starts at N,
/// and `$@-N` counts down to N.
fn number(s: &str, at: Counter) -> String {
    if !s.contains('$') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '$' {
            let start = i;
            while i < chars.len() && chars[i] == '$' {
                i += 1;
            }
            let width = i - start;
            let mut value = at.index;
            if chars.get(i) == Some(&'@') {
                i += 1;
                let down = chars.get(i) == Some(&'-');
                if down {
                    i += 1;
                }
                let digits = i;
                while chars.get(i).is_some_and(char::is_ascii_digit) {
                    i += 1;
                }
                let base = chars[digits..i]
                    .iter()
                    .collect::<String>()
                    .parse::<usize>()
                    .unwrap_or(1);
                value = if down {
                    base.saturating_add(at.count.saturating_sub(at.index))
                } else {
                    base.saturating_add(at.index.saturating_sub(1))
                };
            }
            out.push_str(&format!("{value:0width$}"));
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The HTML profile, which is what every test below means unless it
    /// names another.
    fn expand(abbr: &str, indent: &str) -> Option<(String, usize)> {
        super::expand(abbr, indent, Profile::Html)
    }

    fn ex(abbr: &str) -> String {
        expand(abbr, "  ").expect("should expand").0
    }

    /// Core HTML expansion covers tags, implicit names, classes/IDs,
    /// child/sibling/group combinators, attributes, void tags, custom
    /// elements, and caller-provided indentation.
    #[test]
    fn expand_html_elements_combinators_groups_and_attributes() {
        let cases = [
            ("bare tag", "div", "<div></div>\n"),
            (
                "implicit div",
                ".wrapper",
                "<div class=\"wrapper\"></div>\n",
            ),
            (
                "id and classes",
                "section#hero.a.b",
                "<section id=\"hero\" class=\"a b\"></section>\n",
            ),
            (
                "child nesting",
                "div>span",
                "<div>\n  <span></span>\n</div>\n",
            ),
            ("sibling", "h1+p", "<h1></h1>\n<p></p>\n"),
            (
                "sibling after child",
                "div>h1+p",
                "<div>\n  <h1></h1>\n  <p></p>\n</div>\n",
            ),
            (
                "multiplication",
                "ul>li*3",
                "<ul>\n  <li></li>\n  <li></li>\n  <li></li>\n</ul>\n",
            ),
            (
                "implicit list child",
                "ul>.item*2",
                "<ul>\n  <li class=\"item\"></li>\n  <li class=\"item\"></li>\n</ul>\n",
            ),
            (
                "implicit table cell",
                "tr>.cell",
                "<tr>\n  <td class=\"cell\"></td>\n</tr>\n",
            ),
            ("link default href", "a", "<a href=\"\"></a>\n"),
            (
                "link explicit href",
                "a[href=#top]",
                "<a href=\"#top\"></a>\n",
            ),
            (
                "bare/quoted/valueless attrs",
                "a[href=# title=\"Go home\" download]",
                "<a href=\"#\" title=\"Go home\" download=\"\"></a>\n",
            ),
            (
                "multiple attr groups",
                "a[href=x][title=y]",
                "<a href=\"x\" title=\"y\"></a>\n",
            ),
            (
                "repeated group",
                "(li>a)*2",
                "<li>\n  <a href=\"\"></a>\n</li>\n<li>\n  <a href=\"\"></a>\n</li>\n",
            ),
            (
                "group beside sibling",
                "(h1+p)+footer",
                "<h1></h1>\n<p></p>\n<footer></footer>\n",
            ),
            ("void br", "br", "<br>\n"),
            ("void img", "img[src=a.png]", "<img src=\"a.png\">\n"),
            (
                "hyphenated custom element",
                "my-widget",
                "<my-widget></my-widget>\n",
            ),
            (
                "unknown tag with class",
                "fox.red",
                "<fox class=\"red\"></fox>\n",
            ),
            (
                "unknown tag with child",
                "fox>cub",
                "<fox>\n  <cub></cub>\n</fox>\n",
            ),
            ("ordinary html tag", "html", "<html></html>\n"),
            (
                "ordinary head>title",
                "head>title",
                "<head>\n  <title></title>\n</head>\n",
            ),
            ("caret in text stays literal", "p{2^10}", "<p>2^10</p>\n"),
            (
                "realistic nav block",
                "nav.menu>ul>li.item$*3>a[href=#]{Link $}",
                concat!(
                    "<nav class=\"menu\">\n",
                    "  <ul>\n",
                    "    <li class=\"item1\">\n",
                    "      <a href=\"#\">Link 1</a>\n",
                    "    </li>\n",
                    "    <li class=\"item2\">\n",
                    "      <a href=\"#\">Link 2</a>\n",
                    "    </li>\n",
                    "    <li class=\"item3\">\n",
                    "      <a href=\"#\">Link 3</a>\n",
                    "    </li>\n",
                    "  </ul>\n",
                    "</nav>\n"
                ),
            ),
        ];
        for (label, abbr, want) in cases {
            assert_eq!(ex(abbr), want, "{label}: {abbr}");
        }

        // Embedded double quotes in attribute values are HTML-escaped.
        let quoted = ex("a[title='say \"hi\"']");
        assert!(quoted.contains("title=\"say &quot;hi&quot;\""), "{quoted}");

        // Indentation uses the caller's unit verbatim.
        assert_eq!(
            expand("div>p", "\t").unwrap().0,
            "<div>\n\t<p></p>\n</div>\n"
        );
    }

    /// #1197: inline text, bare text nodes, and modifiers/text following a
    /// multiplier expand properly while invalid post-multiplier syntax fails.
    #[test]
    fn expand_text_nodes_and_post_multiplier_modifiers() {
        let cases = [
            ("inline text", "p{Hello}", "<p>Hello</p>\n"),
            ("class with text", ".x{hi}", "<div class=\"x\">hi</div>\n"),
            (
                "implicit child with text",
                "ul>.x{hi}",
                "<ul>\n  <li class=\"x\">hi</li>\n</ul>\n",
            ),
            (
                "text before multiplier",
                "li{Item $}*2",
                "<li>Item 1</li>\n<li>Item 2</li>\n",
            ),
            (
                "text after multiplier",
                "li*3{Item $}",
                "<li>Item 1</li>\n<li>Item 2</li>\n<li>Item 3</li>\n",
            ),
            (
                "numbered class and text after multiplier",
                "ul>li.item$*2{Item $}",
                "<ul>\n  <li class=\"item1\">Item 1</li>\n  <li class=\"item2\">Item 2</li>\n</ul>\n",
            ),
            (
                "class after multiplier",
                "li*2.x",
                "<li class=\"x\"></li>\n<li class=\"x\"></li>\n",
            ),
            (
                "bare text nodes beside element",
                "p>{Click }+a{here}+{ to continue}",
                "<p>\n  Click \n  <a href=\"\">here</a>\n   to continue\n</p>\n",
            ),
            (
                "repeated bare text node",
                "ul>{Item $}*2",
                "<ul>\n  Item 1\n  Item 2\n</ul>\n",
            ),
        ];
        for (label, abbr, want) in cases {
            assert_eq!(ex(abbr), want, "{label}: {abbr}");
        }
        assert!(expand("(li)*2{x}", "  ").is_none());
        assert!(expand("li*3x", "  ").is_none());
    }

    /// #1108: `$` numbering, zero-padding (`$$$`), descending (`$@-`), custom
    /// start (`$@N`), and `$@-N` work across tags, classes, IDs, attributes,
    /// text, and repeated parents.
    #[test]
    fn expand_numbering_and_modifiers() {
        let lis = |items: &[&str]| -> String { items.iter().map(|i| format!("{i}\n")).collect() };
        let cases = [
            (
                "basic $",
                "li.item$*3",
                lis(&[
                    "<li class=\"item1\"></li>",
                    "<li class=\"item2\"></li>",
                    "<li class=\"item3\"></li>",
                ]),
            ),
            (
                "zero-padded $$$",
                "li#row$$$*2",
                lis(&["<li id=\"row001\"></li>", "<li id=\"row002\"></li>"]),
            ),
            (
                "descending text",
                "li{Step $@-}*3",
                lis(&["<li>Step 3</li>", "<li>Step 2</li>", "<li>Step 1</li>"]),
            ),
            (
                "descending attr value",
                "li[data-i=$@-]*2",
                lis(&["<li data-i=\"2\"></li>", "<li data-i=\"1\"></li>"]),
            ),
            (
                "descending attr name",
                "li[data-$@-]*2",
                lis(&["<li data-2=\"\"></li>", "<li data-1=\"\"></li>"]),
            ),
            (
                "ascending attr name",
                "li[data-$=x]*2",
                lis(&["<li data-1=\"x\"></li>", "<li data-2=\"x\"></li>"]),
            ),
            (
                "padded descending",
                "li{$$@-}*2",
                lis(&["<li>02</li>", "<li>01</li>"]),
            ),
            (
                "descending class",
                "li.item$@-*3",
                lis(&[
                    "<li class=\"item3\"></li>",
                    "<li class=\"item2\"></li>",
                    "<li class=\"item1\"></li>",
                ]),
            ),
            (
                "start at N",
                "li#id$@5*2",
                lis(&["<li id=\"id5\"></li>", "<li id=\"id6\"></li>"]),
            ),
            (
                "tag name numbering",
                "h$@2*2",
                lis(&["<h2></h2>", "<h3></h3>"]),
            ),
            (
                "descending to N",
                "li.a$@-3*2",
                lis(&["<li class=\"a4\"></li>", "<li class=\"a3\"></li>"]),
            ),
            ("outside repetition", "p{$@-}", "<p>1</p>\n".to_string()),
        ];
        for (label, abbr, want) in cases {
            assert_eq!(ex(abbr), want, "{label}: {abbr}");
        }

        // A child numbers from its repeated parent, modifier and all.
        let out = ex("ul>li*3>a{Item $@3}");
        for n in 3..=5 {
            assert!(out.contains(&format!(">Item {n}</a>")), "{out}");
        }
        assert!(!out.contains('@'), "{out}");
    }

    /// Caret placement lands inside the first empty element, ignores markup
    /// embedded in text or attribute values, and otherwise falls to the end of
    /// the last line (before the trailing newline).
    #[test]
    fn expand_caret_lands_in_first_empty_element_ignoring_literal_markup() {
        let (out, caret) = expand("div>span", "  ").unwrap();
        assert_eq!(&out[caret..caret + 7], "</span>");

        let (out, caret) = expand("p{hi}", "  ").unwrap();
        assert_eq!(caret, out.len() - 1);
        assert_eq!(&out[caret..], "\n");

        let (out, caret) = expand("p{a></b}+span", "  ").unwrap();
        assert_eq!(&out[caret..], "</span>\n");

        let (out, caret) = expand("a[title=\"></\"]", "  ").unwrap();
        assert_eq!(out, "<a href=\"\" title=\"></\"></a>\n");
        assert_eq!(&out[caret..], "</a>\n");
    }

    /// XML and JSX profiles self-close void elements in their own syntax,
    /// rename JSX `class`/`for`, preserve XML namespaces, and reject
    /// dialect-inappropriate aliases (`#1230`).
    #[test]
    fn expand_xml_and_jsx_profiles() {
        assert_eq!(
            super::expand("br+img[src=a]", "  ", Profile::Xml)
                .unwrap()
                .0,
            "<br/>\n<img src=\"a\"/>\n"
        );
        assert_eq!(
            super::expand("xsl:template>xsl:value-of", "  ", Profile::Xml)
                .unwrap()
                .0,
            "<xsl:template>\n  <xsl:value-of></xsl:value-of>\n</xsl:template>\n"
        );
        assert!(super::expand("input:email", "  ", Profile::Xml).is_none());

        assert_eq!(
            super::expand("img.hero+label[for=q]", "  ", Profile::Jsx)
                .unwrap()
                .0,
            "<img className=\"hero\" />\n<label htmlFor=\"q\"></label>\n"
        );
        assert_eq!(
            super::expand("input:checkbox", "  ", Profile::Jsx)
                .unwrap()
                .0,
            "<input type=\"checkbox\" name=\"\" id=\"\" />\n"
        );
        assert!(super::expand("form>btn:x", "  ", Profile::Jsx).is_none());
    }

    /// #1640: `^` climbs one level per caret, clamps at the document or group
    /// root, continues with siblings/repeats, and rejects climbs with nothing
    /// to climb out of or into.
    #[test]
    fn expand_climb_up_operator_levels_clamping_and_rejections() {
        let cases = [
            (
                "issue example",
                "header>nav>a*2^h1",
                "<header>\n  <nav>\n    <a href=\"\"></a>\n    <a href=\"\"></a>\n  </nav>\n  <h1></h1>\n</header>\n",
            ),
            (
                "single climb",
                "div>ul>li^p",
                "<div>\n  <ul>\n    <li></li>\n  </ul>\n  <p></p>\n</div>\n",
            ),
            (
                "double climb",
                "div>ul>li^^p",
                "<div>\n  <ul>\n    <li></li>\n  </ul>\n</div>\n<p></p>\n",
            ),
            (
                "card sibling climb",
                "div.card>h2^div.card>h2",
                "<div class=\"card\">\n  <h2></h2>\n</div>\n<div class=\"card\">\n  <h2></h2>\n</div>\n",
            ),
            (
                "extra carets stop at top",
                "div>p^^span",
                "<div>\n  <p></p>\n</div>\n<span></span>\n",
            ),
            (
                "extra carets stop at group",
                "section>(ul>li^^^p)+footer",
                "<section>\n  <ul>\n    <li></li>\n  </ul>\n  <p></p>\n  <footer></footer>\n</section>\n",
            ),
            (
                "siblings and repeats after climb",
                "ul>li^p*2+hr",
                "<ul>\n  <li></li>\n</ul>\n<p></p>\n<p></p>\n<hr>\n",
            ),
        ];
        for (label, abbr, want) in cases {
            assert_eq!(ex(abbr), want, "{label}: {abbr}");
        }

        for (label, bad) in [
            ("trailing caret", "ul>li^"),
            ("math expression", "x^2"),
            ("numeric power", "2^10"),
            ("group top climbs nowhere", "(p^span)"),
        ] {
            assert!(expand(bad, "  ").is_none(), "{label}: {bad}");
        }
    }

    /// Invalid abbreviations, prose, unknown bare words, unbalanced delimiters,
    /// dangling operators, and void elements with content refuse to expand.
    #[test]
    fn expand_refuses_invalid_syntax_prose_and_void_children() {
        for (label, bad) in [
            ("empty", ""),
            ("whitespace", "   "),
            ("prose", "just some words"),
            ("unknown bare word", "fox"),
            ("void with child", "img>span"),
            ("void with text", "br{text}"),
            ("implicit void with child", "map>.x>span"),
            ("unclosed paren", "div>(span"),
            ("unclosed bracket", "a[href=#"),
            ("unclosed brace", "p{text"),
            ("dangling child", "div>"),
            ("dangling sibling", "div+"),
            ("leading multiplier", "*3"),
        ] {
            assert!(expand(bad, "  ").is_none(), "{label}: {bad:?}");
        }
        // Controls: sibling after void and known bare tag still expand.
        assert!(expand("img+span", "  ").is_some());
        assert!(expand("section", "  ").is_some());
    }

    /// Repeat counts and nested repeat products are capped so typos cannot
    /// allocate unbounded output.
    #[test]
    fn expand_enforces_repeat_and_output_size_caps() {
        assert!(expand("div*1000", "  ").is_some());
        assert!(expand("div*1001", "  ").is_none());
        assert!(expand("div*0", "  ").is_none());
        assert!(expand("div*1000>span*1000", "  ").is_none());
        assert!(expand("(div>(span*1000))*1000", "  ").is_none());
        assert!(expand("div*100>span*100", "  ").is_some());
    }

    /// `abbreviation_before` scans leftwards from the caret, includes `^`
    /// climbs (`#1640`), and stops at indentation or earlier markup.
    #[test]
    fn abbreviation_before_extracts_abbreviation_and_stops_at_boundaries() {
        let cases = [
            ("spaces before abbr", "  ul>li*3", 9, Some((2, "ul>li*3"))),
            ("tabs before abbr", "\t\tdiv", 5, Some((2, "div"))),
            (
                "earlier tag not swallowed",
                "<div>span",
                9,
                Some((5, "span")),
            ),
            (
                "includes climb carets",
                "  header>nav>a*2^h1",
                19,
                Some((2, "header>nav>a*2^h1")),
            ),
            ("whitespace only", "   ", 3, None),
            ("caret at col 0", "div", 0, None),
        ];
        for (label, line, col, want) in cases {
            let got = abbreviation_before(line, col);
            assert_eq!(got.as_ref().map(|(s, a)| (*s, a.as_str())), want, "{label}");
        }
    }

    /// #1230: colon aliases expand standalone or inside compounds, accept
    /// explicit `#id`/attribute overrides, and refuse unknown colon names in HTML.
    #[test]
    fn expand_colon_aliases_override_defaults_and_reject_unknown() {
        let cases = [
            (
                "compound with aliases and lorem",
                "form>input:email+input:password+btn:s+p>lorem5",
                "<form>\n  <input type=\"email\" name=\"\" id=\"\">\n  \
                 <input type=\"password\" name=\"\" id=\"\">\n  \
                 <button type=\"submit\"></button>\n  \
                 <p>Lorem ipsum dolor sit amet.</p>\n</form>\n",
            ),
            (
                "lone input:text",
                "input:text",
                "<input type=\"text\" name=\"\" id=\"\">\n",
            ),
            ("lone a:link", "a:link", "<a href=\"http://\"></a>\n"),
            (
                "lone link:css",
                "link:css",
                "<link rel=\"stylesheet\" href=\"style.css\">\n",
            ),
            (
                "lone form:post",
                "form:post",
                "<form action=\"\" method=\"post\"></form>\n",
            ),
            (
                "explicit id and attr override defaults",
                "input:text#q[name=query]",
                "<input id=\"q\" type=\"text\" name=\"query\">\n",
            ),
        ];
        for (label, abbr, want) in cases {
            assert_eq!(ex(abbr), want, "{label}: {abbr}");
        }
        assert!(expand("form>input:bogus", "  ").is_none());
        assert!(expand("div>svg:rect", "  ").is_none());
    }

    /// #1230: `lorem` and `loremN` emit bare placeholder text while near misses
    /// (`loremipsum`, `lorem0`) stay rejected.
    #[test]
    fn expand_lorem_generates_text_and_rejects_near_misses() {
        assert_eq!(ex("lorem3"), "Lorem ipsum dolor.\n");
        assert_eq!(
            ex("div>h1+lorem4"),
            "<div>\n  <h1></h1>\n  Lorem ipsum dolor sit.\n</div>\n"
        );
        let words = ex("lorem");
        assert_eq!(words.split_whitespace().count(), 30, "{words}");
        assert!(expand("loremipsum", "  ").is_none());
        assert!(expand("lorem0", "  ").is_none());
    }

    /// The page `!` writes in VS Code, with a four-space indent and `|` for
    /// the caret.
    const PAGE: &str = "<!DOCTYPE html>
<html lang=\"en\">
<head>
    <meta charset=\"UTF-8\">
    <meta name=\"viewport\" content=\"width=device-width, initial-scale=1.0\">
    <title>Document</title>
</head>
<body>
    |
</body>
</html>
";

    /// `expand`'s result with `|` spliced in at the caret.
    fn with_caret(abbr: &str) -> Option<String> {
        expand(abbr, "    ").map(|(mut out, caret)| {
            out.insert(caret, '|');
            out
        })
    }

    /// #1550: `!`, `html:5`, `doc`, and `!!!` expand HTML document snippets
    /// using the caller's indent unit, while near misses and XML/JSX reject them.
    #[test]
    fn expand_html_page_snippets_indent_and_reject_near_misses() {
        let doc = PAGE.strip_prefix("<!DOCTYPE html>\n").unwrap();
        for (abbr, want) in [
            ("!", PAGE),
            ("html:5", PAGE),
            ("doc", doc),
            ("!!!", "<!DOCTYPE html>|\n"),
        ] {
            assert_eq!(with_caret(abbr).as_deref(), Some(want), "{abbr}");
        }

        let (page, _) = expand("!", "\t").unwrap();
        assert!(page.contains("\n\t<meta charset=\"UTF-8\">\n"), "{page}");
        assert!(page.contains("<body>\n\t\n</body>"), "{page}");

        for abbr in ["!!", "!!!!", "html:4", "html:5x", "docs", "!div"] {
            assert!(
                !expand(abbr, "  ").is_some_and(|(o, _)| o.contains("<head>")),
                "{abbr:?} wrote a page"
            );
        }
        for profile in [Profile::Xml, Profile::Jsx] {
            for abbr in ["!", "html:5", "!!!"] {
                assert_eq!(
                    super::expand(abbr, "  ", profile),
                    None,
                    "{abbr:?} in {profile:?}"
                );
            }
        }
    }

    const NAV_PAGE: &str = "<ul>\n  <li>Home</li>\n  <li>About</li>\n</ul>\n<p>Some text</p>\n";

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(String::from).collect()
    }

    /// #1557: `wrap` indents wrapped lines, nests into the innermost element,
    /// repeats per line on bare `*` (ignoring quoted `*`), supports inline
    /// wraps, and rejects empty/invalid/void wrappers.
    #[test]
    fn wrap_handles_nesting_per_line_repeat_inline_quotes_and_rejections() {
        let ul = lines("<ul>\n  <li>Home</li>\n  <li>About</li>\n</ul>");
        assert_eq!(
            wrap("nav.menu", WrapContent::Lines(&ul), "  ", Profile::Html).unwrap(),
            "<nav class=\"menu\">\n  <ul>\n    <li>Home</li>\n    <li>About</li>\n  </ul>\n</nav>\n"
        );

        let three = lines("Home\nAbout\nContact");
        assert_eq!(
            wrap("ul>li*", WrapContent::Lines(&three), "  ", Profile::Html).unwrap(),
            "<ul>\n  <li>Home</li>\n  <li>About</li>\n  <li>Contact</li>\n</ul>\n"
        );

        let one = lines("<p>hi</p>");
        assert_eq!(
            wrap("div>section", WrapContent::Lines(&one), "\t", Profile::Html).unwrap(),
            "<div>\n\t<section>\n\t\t<p>hi</p>\n\t</section>\n</div>\n"
        );
        assert_eq!(
            wrap("b", WrapContent::Inline("Home"), "  ", Profile::Html).unwrap(),
            "<b>Home</b>\n",
            "part of a line stays on its line; a lone word is a tag here"
        );

        let two = lines("a\nb");
        assert_eq!(
            wrap(
                "div[title='*']",
                WrapContent::Lines(&two),
                "  ",
                Profile::Html
            )
            .unwrap(),
            "<div title=\"*\">\n  a\n  b\n</div>\n"
        );

        let x = lines("x");
        for bad in ["", "div>", "img"] {
            assert_eq!(
                wrap(bad, WrapContent::Lines(&x), "  ", Profile::Html),
                None,
                "{bad:?}"
            );
        }
    }

    /// #1557: `elements` pairs tags past comments, quoted `>`, void elements,
    /// and script bodies, and pairs an XML-style explicitly closed void tag so
    /// `rename_tag` updates both tags.
    #[test]
    fn elements_pairs_tags_skips_non_markup_and_handles_closed_void_tags() {
        let text =
            "<div a=\"x>y\"><!-- <p> --><br><img src=x/><script>if (a < b) {}</script></div>";
        let all = elements(text);
        let names: Vec<&str> = all.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["div", "br", "img", "script"]);
        assert_eq!(all[0].outer(), 0..text.len());
        assert_eq!(all[1].close, None);
        assert!(all[3].close.is_some(), "the script closes, its `<` aside");

        let void_closed = "<form><input>value</input><br></form>";
        let all = elements(void_closed);
        let input = all.iter().find(|e| e.name == "input").unwrap();
        assert_eq!(input.outer(), 6..void_closed.find("<br>").unwrap());
        assert_eq!(all.iter().find(|e| e.name == "br").unwrap().close, None);
        assert_eq!(
            rename_tag(void_closed, 8, "field").unwrap(),
            "<form><field>value</field><br></form>"
        );
    }

    /// #1557: `matching_tag` hops between opening and closing tags and returns
    /// `None` off a tag or on a void element.
    #[test]
    fn matching_tag_hops_paired_tags_and_ignores_unpaired() {
        let close = NAV_PAGE.find("</ul>").unwrap();
        assert_eq!(matching_tag(NAV_PAGE, 1), Some(close));
        assert_eq!(matching_tag(NAV_PAGE, close + 2), Some(0));
        let li = NAV_PAGE.find("<li>").unwrap();
        assert_eq!(matching_tag(NAV_PAGE, li + 1), NAV_PAGE.find("</li>"));

        let home = NAV_PAGE.find("Home").unwrap();
        assert_eq!(matching_tag(NAV_PAGE, home), None);
        assert_eq!(matching_tag("<br>", 1), None);
    }

    /// #1557: `remove_tag` drops paired tags and dedents inner lines;
    /// `rename_tag` renames both tags; both reject invalid names or plain text.
    #[test]
    fn remove_and_rename_tag_edit_both_tags_and_reject_invalid() {
        let in_ul = NAV_PAGE.find("Home").unwrap() - 6;
        let (out, caret) = remove_tag(NAV_PAGE, in_ul, "  ").unwrap();
        assert_eq!(out, "<li>Home</li>\n<li>About</li>\n<p>Some text</p>\n");
        assert_eq!(caret, 0);

        let p = NAV_PAGE.find("Some").unwrap();
        let (out, caret) = remove_tag(NAV_PAGE, p, "  ").unwrap();
        assert!(out.ends_with("</ul>\nSome text\n"), "{out}");
        assert_eq!(&out[caret..caret + 4], "Some");

        let out = rename_tag(NAV_PAGE, 1, "ol").unwrap();
        assert_eq!(
            out,
            NAV_PAGE.replace("<ul>", "<ol>").replace("</ul>", "</ol>")
        );
        let at = NAV_PAGE.find("About").unwrap();
        let out = rename_tag(NAV_PAGE, at, "dt").unwrap();
        assert!(
            out.contains("<dt>About</dt>") && out.contains("<li>Home</li>"),
            "{out}"
        );

        assert_eq!(rename_tag(NAV_PAGE, 1, "1x"), None);
        assert_eq!(rename_tag(NAV_PAGE, 1, "a b"), None);
        assert_eq!(rename_tag("just text", 2, "div"), None);
        assert_eq!(remove_tag("just text", 2, "  "), None);
    }

    /// #1557: Balance outward grows the selection a step at a time, and
    /// inward walks it back.
    #[test]
    fn balance_grows_and_shrinks_one_step_at_a_time() {
        let home = NAV_PAGE.find("Home").unwrap();
        let li = NAV_PAGE.find("<li>").unwrap();
        let li_end = NAV_PAGE.find("</li>").unwrap() + 5;
        let step1 = balance_out(NAV_PAGE, home + 1..home + 1).unwrap();
        assert_eq!(&NAV_PAGE[step1.clone()], "Home");
        let step2 = balance_out(NAV_PAGE, step1.clone()).unwrap();
        assert_eq!(step2, li..li_end);
        let step3 = balance_out(NAV_PAGE, step2.clone()).unwrap();
        assert_eq!(&NAV_PAGE[step3.clone()], "<li>Home</li>\n  <li>About</li>");
        let ul = balance_out(NAV_PAGE, step3.clone()).unwrap();
        assert_eq!(
            &NAV_PAGE[ul.clone()],
            &NAV_PAGE[..NAV_PAGE.find("</ul>").unwrap() + 5]
        );
        assert_eq!(balance_in(NAV_PAGE, ul), Some(step3.clone()));
        assert_eq!(balance_in(NAV_PAGE, step3), Some(step2.clone()));
        assert_eq!(balance_in(NAV_PAGE, step2), Some(step1));
    }
}
