//! The Keyboard Shortcuts recorder. Show the target and the complete
//! shortcut before Enter changes keybindings.json. A leader alone never
//! takes a shortcut away from the rest of its sequence.

use super::*;
use crate::command_registry::Command;
use crate::keymap::{Chord, Keymap, MouseContext, Shortcut, display_chord};
use crate::widgets::confirm_frame::{ConfirmFrame, Inset, confirm_width, draw_confirm};
use crate::widgets::message_card::wrap;
use crossterm::event::KeyEventKind;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use std::time::Instant;

impl App {
    /// Expire a recording even on an idle screen. A later key is handled
    /// normally. A complete shortcut awaits an explicit answer.
    pub(super) fn expire_shortcut_capture(&mut self, now: Instant) -> bool {
        if let Some(
            ShortcutCapture::Recording { since, .. } | ShortcutCapture::Second { since, .. },
        ) = &self.shortcut_capture
            && now.saturating_duration_since(*since) >= SHORTCUT_RECORD_WINDOW
        {
            self.shortcut_capture = None;
            self.status = String::from("Shortcut unchanged");
            return true;
        }
        false
    }

    pub(super) fn capture_shortcut_key(&mut self, key: KeyEvent) -> bool {
        use ShortcutCapture::*;
        if self.shortcut_capture.is_none() || self.expire_shortcut_capture(Instant::now()) {
            return false;
        }
        if key.kind == KeyEventKind::Repeat || matches!(key.code, KeyCode::Modifier(_)) {
            return true;
        }
        let Some(capture) = self.shortcut_capture.take() else {
            return false;
        };
        if key.code == KeyCode::Esc {
            self.status = String::from("Shortcut unchanged");
            return true;
        }
        let chord = Chord::from_event(key);
        match capture {
            Recording { cmd, .. } if chord.is_leader() => {
                self.status = format!(
                    "{} — press the second key",
                    display_chord(&chord.to_config_string())
                );
                self.shortcut_capture = Some(Second {
                    cmd,
                    leader: chord,
                    since: Instant::now(),
                });
            }
            Recording { cmd, .. } if is_rebindable_chord(key) => {
                self.preview_shortcut(cmd, Shortcut::single(chord))
            }
            Recording { .. } => {
                self.status = String::from("A shortcut needs a function key or Cmd/Ctrl/Alt")
            }
            Second { cmd, leader, .. } => self.preview_shortcut(
                cmd,
                Shortcut {
                    leader: Some(leader),
                    key: chord,
                },
            ),
            Confirming { cmd, chord, owners } => {
                if key.code == KeyCode::Enter && key.modifiers.is_empty() {
                    self.write_shortcut(cmd, chord, &owners);
                } else {
                    self.status = String::from("Shortcut unchanged");
                }
            }
        }
        true
    }

    fn preview_shortcut(&mut self, cmd: Command, chord: Shortcut) {
        let key = chord.to_config_string();
        if Shortcut::parse(&key) != Some(chord) {
            self.status = String::from("This key cannot be saved in keybindings.json");
            return;
        }
        let owners = self.keymap.displaced(chord, cmd);
        self.status = if owners.is_empty() {
            format!("Enter to bind {key} to “{}”, Esc to cancel", cmd.title())
        } else {
            format!(
                "{key} is {}'s shortcut: Enter to give it to “{}”, Esc to cancel",
                quoted_titles(&owners),
                cmd.title()
            )
        };
        self.shortcut_capture = Some(ShortcutCapture::Confirming { cmd, chord, owners });
    }

    /// Both the modal and its screen reader announcement use this text.
    pub(super) fn shortcut_capture_text(&self) -> Option<(String, String)> {
        use ShortcutCapture::*;
        let (body, action) = match self.shortcut_capture.as_ref()? {
            Recording { cmd, .. } => (
                format!(
                    "{}\nPress a function key or a shortcut with {} or Alt.",
                    cmd.title(),
                    crate::keymap::mod_key_name()
                ),
                "Esc cancels",
            ),
            Second { cmd, leader, .. } => (
                format!(
                    "{}\n{}   …\nPress the second key.",
                    cmd.title(),
                    display_chord(&leader.to_config_string())
                ),
                "Esc cancels",
            ),
            Confirming { cmd, chord, owners } => {
                let mut body = format!(
                    "{}\n{}",
                    cmd.title(),
                    display_chord(&chord.to_config_string())
                );
                if owners.is_empty() {
                    body.push_str("\nNo other global command uses this shortcut.");
                } else {
                    body.push_str(&format!(
                        "\nCurrently assigned to {}",
                        quoted_titles(owners)
                    ));
                }
                for (ctx, pane) in [
                    (MouseContext::Editor, "editor"),
                    (MouseContext::FileTree, "Explorer"),
                ] {
                    if let Some(owner) = self.keymap.scoped_owner(*chord, ctx)
                        && owner != *cmd
                    {
                        body.push_str(&format!(
                            "\nIn the {pane}, “{}” keeps this shortcut.",
                            owner.title()
                        ));
                    }
                }
                (
                    body,
                    if owners.is_empty() {
                        "Enter assigns   Esc cancels"
                    } else {
                        "Enter reassigns   Esc cancels"
                    },
                )
            }
        };
        Some((body, String::from(action)))
    }

    pub(super) fn render_shortcut_capture(&self, frame: &mut ratatui::Frame) {
        let Some((body, action)) = self.shortcut_capture_text() else {
            return;
        };
        let width = confirm_width(frame.area()).saturating_sub(4).max(1) as usize;
        let mut rows: Vec<Line> = wrap(&body, width).into_iter().map(Line::from).collect();
        let warning = matches!(
            &self.shortcut_capture,
            Some(ShortcutCapture::Confirming { owners, .. }) if !owners.is_empty()
        );
        let accent = self.theme.ui(if warning {
            Color::Rgb(0xef, 0xb1, 0x44)
        } else {
            Color::Rgb(0x58, 0xd5, 0xd0)
        });
        let emphasis = Style::default().fg(accent).add_modifier(Modifier::BOLD);
        if let Some(first) = rows.first_mut() {
            first.style = Style::default().add_modifier(Modifier::BOLD);
        }
        rows.push(Line::from(""));
        rows.push(Line::styled(action, emphasis));
        let spec = ConfirmFrame {
            title: if warning {
                " Reassign Keyboard Shortcut "
            } else {
                " Keyboard Shortcut "
            },
            accent,
            title_fg: Color::Black,
            height: rows.len() as u16 + 2,
            inset: Inset::Wide,
        };
        draw_confirm(frame, self.theme, spec, |frame, inner| {
            frame.render_widget(
                Paragraph::new(rows).style(Style::default().fg(self.theme.ui(Color::White))),
                inner,
            );
        });
    }

    fn write_shortcut(&mut self, cmd: Command, shortcut: Shortcut, previous: &[Command]) {
        let chord = shortcut.to_config_string();
        let path = &self.keybindings_file;
        let src = match std::fs::read_to_string(path) {
            Ok(s) => Some(s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                self.status = format!("Could not read {}: {e}", path.display());
                return;
            }
        };
        let Some(text) = crate::keymap::rebind_text(src.as_deref(), cmd.id(), &chord) else {
            self.status = format!(
                "Could not record {chord}. Check {} for invalid entries.",
                path.display()
            );
            return;
        };
        // A sync or external edit since the preview may have changed
        // which command the user would displace. Show it before saving.
        let on_disk = src
            .as_deref()
            .map(|s| Keymap::resolve(s).0)
            .unwrap_or_default();
        if on_disk.displaced(shortcut, cmd) != previous {
            self.keymap = on_disk;
            self.preview_shortcut(cmd, shortcut);
            return;
        }
        if self.save_keymap(text) {
            self.status = if previous.is_empty() {
                format!("{chord} now runs “{}”", cmd.title())
            } else {
                format!(
                    "{chord} now runs “{}” (it ran {})",
                    cmd.title(),
                    quoted_titles(previous)
                )
            };
        }
    }

    /// Delete resets the displayed user binding. Backspace also resets it
    /// with an empty query, and otherwise edits the search as usual.
    pub(super) fn reset_picker_shortcut(&mut self, key: KeyEvent) -> bool {
        let Some(p) = self.list_picker.as_ref() else {
            return false;
        };
        if p.purpose != crate::widgets::list_picker::ListPurpose::KeyboardShortcuts
            || !key.modifiers.is_empty()
            || !(key.code == KeyCode::Delete
                || (key.code == KeyCode::Backspace && p.query.is_empty()))
        {
            return false;
        }
        if key.kind != KeyEventKind::Press {
            return true;
        }
        let Some(cmd) = p
            .selected_row()
            .and_then(|row| row.id.strip_prefix("kb:"))
            .and_then(Command::from_id)
        else {
            return true;
        };
        let Some((chord, scope)) = self.keymap.binding_for(cmd) else {
            self.status = String::from("This command has no user shortcut to reset");
            return true;
        };
        let (query, cursor, selected, scroll) = (p.query.clone(), p.cursor, p.selected, p.scroll);
        let Some(text) = std::fs::read_to_string(&self.keybindings_file)
            .ok()
            .and_then(|src| crate::keymap::reset_text(&src, cmd.id(), chord, scope))
        else {
            self.status = String::from("Could not reset the binding. Check keybindings.json.");
            return true;
        };
        if self.save_keymap(text) {
            self.open_keyboard_shortcuts();
            if let Some(p) = self.list_picker.as_mut() {
                p.restore_view(query, cursor, &format!("kb:{}", cmd.id()), selected, scroll);
            }
            self.status = format!("Reset the shortcut for “{}”", cmd.title());
        }
        true
    }

    fn save_keymap(&mut self, text: String) -> bool {
        let path = &self.keybindings_file;
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Err(e) = crate::config_sync::write_own(path, text) {
            self.status = format!("Could not write {}: {e}", path.display());
            return false;
        }
        self.keymap = Keymap::load_with_warnings(path).0;
        true
    }
}
