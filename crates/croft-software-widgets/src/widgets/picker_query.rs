//! The query field the pickers share: the text typed into Quick Open, the
//! Command Palette, both symbol pickers and the directory, branch and list
//! pickers, with its caret counted in characters, not bytes. Each picker
//! keeps its own `query` and `cursor` and edits them through these. What an
//! edit does to the results (ranking them again, a fresh selection) stays
//! with the picker, so one keystroke never ranks them twice.
//!
//! A picker that also keeps an `anchor` hands its keys to [`edit_key`],
//! which adds a selection (from the anchor to the caret) and the keys that
//! select or clear the whole query (#3283).

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::ops::Range;

use crate::theme::Theme;
use crate::widgets::picker_colours;

/// The byte offset of character `char_idx` in `query`, or its length when
/// `char_idx` is at or past the end.
pub fn byte_offset(query: &str, char_idx: usize) -> usize {
    query
        .char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(query.len())
}

/// How many characters `query` holds: the caret's last place.
pub fn char_count(query: &str) -> usize {
    query.chars().count()
}

/// Insert `c` at the caret and move the caret past it.
pub fn insert(query: &mut String, caret: &mut usize, c: char) {
    query.insert(byte_offset(query, *caret), c);
    *caret += 1;
}

/// Remove the character before the caret and move the caret back onto its
/// place. At the start nothing changes and the answer is false.
pub fn backspace(query: &mut String, caret: &mut usize) -> bool {
    if *caret == 0 {
        return false;
    }
    query.remove(byte_offset(query, *caret - 1));
    *caret -= 1;
    true
}

/// Remove the character after the caret. At the end nothing changes and the
/// answer is false.
pub fn delete(query: &mut String, caret: usize) -> bool {
    if caret >= char_count(query) {
        return false;
    }
    query.remove(byte_offset(query, caret));
    true
}

/// Move the caret one character left, stopping at the start.
pub fn left(caret: &mut usize) {
    *caret = caret.saturating_sub(1);
}

/// Move the caret one character right, stopping at the end.
pub fn right(query: &str, caret: &mut usize) {
    *caret = (*caret + 1).min(char_count(query));
}

/// Move the caret to the end.
pub fn end(query: &str, caret: &mut usize) {
    *caret = char_count(query);
}

/// What a key did to the query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edit {
    /// Not an editing key: the query, caret and selection are as they were.
    Ignored,
    /// Only the caret or the selection moved (or there was nothing to
    /// delete), so the results still answer the query.
    Moved,
    /// The text changed.
    Changed,
}

/// The selected characters, or `None` when nothing is selected. Both ends
/// are held to the query, so an anchor left by a longer one is harmless.
pub fn selection(query: &str, caret: usize, anchor: Option<usize>) -> Option<Range<usize>> {
    let len = char_count(query);
    let (a, b) = (anchor?.min(len), caret.min(len));
    (a != b).then(|| a.min(b)..a.max(b))
}

/// Remove the characters in `range` and leave the caret where they were.
fn remove_range(query: &mut String, caret: &mut usize, range: Range<usize>) {
    query.replace_range(
        byte_offset(query, range.start)..byte_offset(query, range.end),
        "",
    );
    *caret = range.start;
}

/// Delete the selection, if there is one, and let its anchor go.
pub fn delete_selection(query: &mut String, caret: &mut usize, anchor: &mut Option<usize>) -> bool {
    let range = selection(query, *caret, *anchor);
    *anchor = None;
    let Some(range) = range else {
        return false;
    };
    remove_range(query, caret, range);
    true
}

/// Apply one key to the query as a text field does (#3283). `Cmd+A` or
/// `Ctrl+A` selects all of it, `Shift` with a caret key selects up to where
/// the caret lands, and typing or deleting replaces what is selected.
/// `Ctrl+U` and `Cmd+Backspace` clear back to the start, as in
/// [`InputPrompt`](crate::widgets::input_prompt::InputPrompt).
pub fn edit_key(
    key: KeyEvent,
    query: &mut String,
    caret: &mut usize,
    anchor: &mut Option<usize>,
) -> Edit {
    let m = key.modifiers;
    let command = m.intersects(KeyModifiers::CONTROL | KeyModifiers::SUPER);
    let changed = match key.code {
        KeyCode::Left | KeyCode::Right | KeyCode::Home | KeyCode::End => {
            move_caret(
                key.code,
                m.contains(KeyModifiers::SHIFT),
                query,
                caret,
                anchor,
            );
            false
        }
        KeyCode::Char('a' | 'A')
            if command && !m.intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
        {
            *caret = char_count(query);
            *anchor = Some(0);
            false
        }
        KeyCode::Char('u' | 'U') if m == KeyModifiers::CONTROL => {
            clear_to_start(query, caret, anchor)
        }
        KeyCode::Backspace if m.contains(KeyModifiers::SUPER) => {
            clear_to_start(query, caret, anchor)
        }
        KeyCode::Backspace => delete_selection(query, caret, anchor) || backspace(query, caret),
        KeyCode::Delete => delete_selection(query, caret, anchor) || delete(query, *caret),
        KeyCode::Char(c) if !command => {
            delete_selection(query, caret, anchor);
            insert(query, caret, c);
            true
        }
        _ => return Edit::Ignored,
    };
    if changed { Edit::Changed } else { Edit::Moved }
}

/// A picker with a query field that holds a selection (#3283).
pub trait QueryField {
    /// The query, its caret, and where its selection started.
    fn field(&mut self) -> (&mut String, &mut usize, &mut Option<usize>);

    /// Rank the results again, from the top. A picker whose results come
    /// from elsewhere leaves this out and asks for them itself.
    fn rank(&mut self) {}

    /// Give a key to the field ([`edit_key`]). The results are ranked again
    /// only when its text changed, which is what the answer says.
    fn edit_key(&mut self, key: KeyEvent) -> bool {
        let (query, caret, anchor) = self.field();
        let changed = edit_key(key, query, caret, anchor) == Edit::Changed;
        if changed {
            self.rank();
        }
        changed
    }

    /// Type `c` at the caret, over the selection if there is one.
    fn push_char(&mut self, c: char) {
        self.edit_key(KeyEvent::from(KeyCode::Char(c)));
    }
}

/// Delete the selection, or without one everything before the caret.
fn clear_to_start(query: &mut String, caret: &mut usize, anchor: &mut Option<usize>) -> bool {
    if delete_selection(query, caret, anchor) {
        return true;
    }
    let end = (*caret).min(char_count(query));
    remove_range(query, caret, 0..end);
    end > 0
}

/// Move the caret for an arrow, Home or End. With `select` the selection
/// grows or shrinks from its anchor; without it an arrow leaves a selection
/// at that end of it, as in any text field.
fn move_caret(
    code: KeyCode,
    select: bool,
    query: &str,
    caret: &mut usize,
    anchor: &mut Option<usize>,
) {
    if select {
        anchor.get_or_insert(*caret);
    } else {
        let selected = selection(query, *caret, *anchor);
        *anchor = None;
        match (code, selected) {
            (KeyCode::Left, Some(range)) => {
                *caret = range.start;
                return;
            }
            (KeyCode::Right, Some(range)) => {
                *caret = range.end;
                return;
            }
            _ => {}
        }
    }
    match code {
        KeyCode::Left => left(caret),
        KeyCode::Right => right(query, caret),
        KeyCode::Home => *caret = 0,
        _ => end(query, caret),
    }
}

/// The prompt row of a boxed picker: its `glyph`, then the query.
pub fn prompt(
    glyph: &'static str,
    query: &str,
    caret: usize,
    anchor: Option<usize>,
    theme: Theme,
) -> Line<'static> {
    let text = Style::default()
        .fg(theme.ui(picker_colours::TEXT))
        .add_modifier(Modifier::BOLD);
    let caret_style = Style::default()
        .fg(theme.ui(picker_colours::BODY))
        .bg(theme.ui(picker_colours::TEXT))
        .add_modifier(Modifier::SLOW_BLINK);
    let selected = text.bg(theme.ui(picker_colours::SELECTION));
    let glyph_style = Style::default().fg(theme.ui(picker_colours::PROMPT));
    let mut line = vec![Span::styled(glyph, glyph_style)];
    line.extend(spans(query, caret, anchor, text, selected, caret_style));
    Line::from(line)
}

/// The query as a boxed popup draws it: the selection on `selected`'s
/// background, and the caret as a painted block (a space past the end).
fn spans(
    query: &str,
    caret: usize,
    anchor: Option<usize>,
    text: Style,
    selected: Style,
    caret_style: Style,
) -> Vec<Span<'static>> {
    // Counted once: a pasted query can be long, and this runs every redraw.
    let len = char_count(query);
    let caret = caret.min(len);
    let range = selection(query, caret, anchor).unwrap_or(0..0);
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut run = String::new();
    let mut run_style = text;
    for (i, c) in query.chars().chain(std::iter::once(' ')).enumerate() {
        if i == len && i != caret {
            break;
        }
        let style = if i == caret {
            caret_style
        } else if range.contains(&i) {
            selected
        } else {
            text
        };
        if style != run_style && !run.is_empty() {
            out.push(Span::styled(std::mem::take(&mut run), run_style));
        }
        run_style = style;
        run.push(c);
    }
    if !run.is_empty() {
        out.push(Span::styled(run, run_style));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A field holding `query` with the caret at its end.
    struct Field(String, usize, Option<usize>);

    impl Field {
        fn new(query: &str) -> Self {
            Self(query.into(), char_count(query), None)
        }

        fn press(&mut self, code: KeyCode, m: KeyModifiers) -> Edit {
            edit_key(
                KeyEvent::new(code, m),
                &mut self.0,
                &mut self.1,
                &mut self.2,
            )
        }

        fn selected(&self) -> Option<Range<usize>> {
            selection(&self.0, self.1, self.2)
        }
    }

    const NONE: KeyModifiers = KeyModifiers::NONE;

    /// #3283: Cmd+A (Ctrl+A on Linux) selects the query, and the next
    /// character, Backspace, Delete, Ctrl+U or Cmd+Backspace replaces it.
    #[test]
    fn select_all_then_an_edit_replaces_the_whole_query() {
        for m in [KeyModifiers::SUPER, KeyModifiers::CONTROL] {
            let mut f = Field::new("é日x");
            assert_eq!(f.press(KeyCode::Char('a'), m), Edit::Moved);
            assert_eq!(f.selected(), Some(0..3));
            assert_eq!(f.press(KeyCode::Char('q'), NONE), Edit::Changed);
            assert_eq!((f.0.as_str(), f.1, f.selected()), ("q", 1, None));
        }
        for (code, m) in [
            (KeyCode::Backspace, NONE),
            (KeyCode::Delete, NONE),
            (KeyCode::Char('u'), KeyModifiers::CONTROL),
            (KeyCode::Backspace, KeyModifiers::SUPER),
        ] {
            let mut f = Field::new("abc");
            f.press(KeyCode::Char('a'), KeyModifiers::SUPER);
            assert_eq!(f.press(code, m), Edit::Changed);
            assert_eq!((f.0.as_str(), f.1, f.2), ("", 0, None));
        }
    }

    #[test]
    fn clearing_removes_what_is_before_the_caret_and_nothing_when_at_the_start() {
        for (code, m) in [
            (KeyCode::Char('u'), KeyModifiers::CONTROL),
            (KeyCode::Backspace, KeyModifiers::SUPER),
        ] {
            let mut f = Field::new("abcd");
            f.press(KeyCode::Left, NONE);
            assert_eq!(f.press(code, m), Edit::Changed);
            assert_eq!((f.0.as_str(), f.1), ("d", 0));
            assert_eq!(f.press(code, m), Edit::Moved, "nothing left to clear");
            assert_eq!(f.0, "d");
        }
    }

    #[test]
    fn shift_selects_from_where_the_caret_was_and_a_plain_arrow_lets_go() {
        let mut f = Field::new("abcd");
        f.press(KeyCode::Home, NONE);
        f.press(KeyCode::End, KeyModifiers::SHIFT);
        assert_eq!(f.selected(), Some(0..4));
        f.press(KeyCode::Left, KeyModifiers::SHIFT);
        assert_eq!(f.selected(), Some(0..3));
        f.press(KeyCode::Left, NONE);
        assert_eq!((f.1, f.selected()), (0, None));
        f.press(KeyCode::Right, KeyModifiers::SHIFT);
        f.press(KeyCode::Right, KeyModifiers::SHIFT);
        f.press(KeyCode::Right, NONE);
        assert_eq!((f.1, f.selected()), (2, None));
        f.press(KeyCode::Home, KeyModifiers::SHIFT);
        assert_eq!(
            f.press(KeyCode::Char('Z'), KeyModifiers::SHIFT),
            Edit::Changed
        );
        assert_eq!((f.0.as_str(), f.1), ("Zcd", 1));
    }

    #[test]
    fn a_chord_that_edits_nothing_is_ignored_and_keeps_the_selection() {
        let mut f = Field::new("ab");
        f.press(KeyCode::Char('a'), KeyModifiers::SUPER);
        assert_eq!(
            f.press(KeyCode::Char('j'), KeyModifiers::CONTROL),
            Edit::Ignored
        );
        assert_eq!(f.press(KeyCode::Up, NONE), Edit::Ignored);
        assert_eq!((f.0.as_str(), f.selected()), ("ab", Some(0..2)));
    }

    #[test]
    fn the_drawn_query_marks_the_selection_and_the_caret() {
        use ratatui::style::Color;
        let (text, sel, caret) = (
            Style::default(),
            Style::default().bg(Color::Blue),
            Style::default().bg(Color::White),
        );
        let drawn = |q: &str, c: usize, a: Option<usize>| -> Vec<(String, Style)> {
            spans(q, c, a, text, sel, caret)
                .into_iter()
                .map(|s| (s.content.into_owned(), s.style))
                .collect()
        };
        assert_eq!(drawn("", 0, None), [(" ".to_string(), caret)]);
        assert_eq!(
            drawn("abc", 3, Some(0)),
            [("abc".to_string(), sel), (" ".to_string(), caret)]
        );
        assert_eq!(
            drawn("abcd", 1, Some(3)),
            [
                ("a".to_string(), text),
                ("b".to_string(), caret),
                ("c".to_string(), sel),
                ("d".to_string(), text)
            ]
        );
    }

    #[test]
    fn insert_puts_the_character_at_the_caret_and_moves_past_it() {
        let (mut q, mut c) = (String::from("ad"), 1);
        insert(&mut q, &mut c, 'b');
        insert(&mut q, &mut c, 'c');
        assert_eq!((q.as_str(), c), ("abcd", 3));
        let (mut q, mut c) = (String::new(), 0);
        insert(&mut q, &mut c, 'x');
        assert_eq!((q.as_str(), c), ("x", 1));
    }

    #[test]
    fn the_caret_counts_characters_not_bytes() {
        // "é" and "日" take two and three bytes; the caret steps over each.
        let (mut q, mut c) = (String::from("é日"), 2);
        insert(&mut q, &mut c, 'z');
        assert_eq!((q.as_str(), c), ("é日z", 3));
        assert!(backspace(&mut q, &mut c));
        assert!(backspace(&mut q, &mut c));
        assert_eq!((q.as_str(), c), ("é", 1));
        let (mut q, c) = (String::from("é日"), 0);
        assert!(delete(&mut q, c));
        assert_eq!(q, "日");
        assert_eq!(byte_offset("é日", 1), 2);
        assert_eq!(byte_offset("é日", 2), 5);
        assert_eq!(byte_offset("é日", 9), 5);
    }

    #[test]
    fn backspace_at_the_start_and_delete_at_the_end_change_nothing() {
        let (mut q, mut c) = (String::from("ab"), 0);
        assert!(!backspace(&mut q, &mut c));
        assert_eq!((q.as_str(), c), ("ab", 0));
        assert!(!delete(&mut q, 2));
        assert_eq!(q, "ab");
        let (mut q, mut c) = (String::new(), 0);
        assert!(!backspace(&mut q, &mut c));
        assert!(!delete(&mut q, c));
    }

    #[test]
    fn backspace_and_delete_remove_one_character_either_side_of_the_caret() {
        let (mut q, mut c) = (String::from("abcd"), 2);
        assert!(backspace(&mut q, &mut c));
        assert_eq!((q.as_str(), c), ("acd", 1));
        assert!(delete(&mut q, c));
        assert_eq!((q.as_str(), c), ("ad", 1));
    }

    #[test]
    fn the_caret_moves_within_the_query_and_stops_at_both_ends() {
        let q = "abc";
        let mut c = 1;
        left(&mut c);
        left(&mut c);
        assert_eq!(c, 0);
        right(q, &mut c);
        right(q, &mut c);
        right(q, &mut c);
        right(q, &mut c);
        assert_eq!(c, 3);
        c = 0;
        end(q, &mut c);
        assert_eq!(c, 3);
        let mut c = 1;
        end("日本", &mut c);
        assert_eq!(c, 2);
    }
}
