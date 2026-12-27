//! Drawing the pane: each cell's text and colours, selections, overlays, decorations and
//! notes.

use super::*;

/// Map an alacritty cell color to ratatui through the theme's 16-color ANSI
/// palette: Named colors and Indexed 0-15 resolve to the palette's RGB (so a
/// pane renders the same on every host terminal, the way VS Code owns its
/// terminal palette); true-color cells pass through; higher indexes keep the
/// standard 256-color cube the host renders.
pub(super) fn ansi_to_ratatui(c: AnsiColor, palette: &[(u8, u8, u8); 16]) -> Option<Color> {
    match c {
        AnsiColor::Spec(rgb) => Some(Color::Rgb(rgb.r, rgb.g, rgb.b)),
        AnsiColor::Indexed(i) if i < 16 => Some(pal(palette, i as usize)),
        AnsiColor::Indexed(i) => Some(Color::Indexed(i)),
        AnsiColor::Named(named) => named_to_ratatui(named, palette),
    }
}

pub(super) fn pal(palette: &[(u8, u8, u8); 16], i: usize) -> Color {
    let (r, g, b) = palette[i];
    Color::Rgb(r, g, b)
}

pub(super) fn named_to_ratatui(n: NamedColor, palette: &[(u8, u8, u8); 16]) -> Option<Color> {
    use NamedColor::*;
    match n {
        Foreground | Background | Cursor | DimForeground => None,
        Black | DimBlack => Some(pal(palette, 0)),
        Red | DimRed => Some(pal(palette, 1)),
        Green | DimGreen => Some(pal(palette, 2)),
        Yellow | DimYellow => Some(pal(palette, 3)),
        Blue | DimBlue => Some(pal(palette, 4)),
        Magenta | DimMagenta => Some(pal(palette, 5)),
        Cyan | DimCyan => Some(pal(palette, 6)),
        White | DimWhite => Some(pal(palette, 7)),
        BrightBlack => Some(pal(palette, 8)),
        BrightRed => Some(pal(palette, 9)),
        BrightGreen => Some(pal(palette, 10)),
        BrightYellow => Some(pal(palette, 11)),
        BrightBlue => Some(pal(palette, 12)),
        BrightMagenta => Some(pal(palette, 13)),
        BrightCyan => Some(pal(palette, 14)),
        BrightWhite => Some(pal(palette, 15)),
        BrightForeground => None,
    }
}

/// Width reserved at the right edge of a terminal pane when timestamps are
/// shown (#953): 1 separator cell plus up to 10 cells for `"⚠ HH:MM:SS"`.
pub(super) const TIMESTAMP_GUTTER_COLS: u16 = 11;

/// Columns reserved for the right-hand timestamp gutter (#953): `0` when
/// timestamps are off, an alt-screen app owns the viewport, or the pane is too
/// narrow to spare the gutter while keeping readable output.
pub(super) fn timestamp_gutter_width(
    show_timestamps: bool,
    alt_screen: bool,
    inner_width: u16,
) -> u16 {
    if show_timestamps && !alt_screen && inner_width > TIMESTAMP_GUTTER_COLS + 4 {
        TIMESTAMP_GUTTER_COLS
    } else {
        0
    }
}

impl PtyTerminal {
    /// The ink of a command that went well (a finished command's dot, a
    /// normal OSC 9;4 gauge): VS Code's blue on a boxed theme; on Croft Loch
    /// the accent eased a quarter of the way into the canvas, so success
    /// reads as on-palette and quieter than a failure's red.
    pub(super) fn quiet_ok_ink(&self) -> Color {
        match crate::theme::tones(self.theme) {
            Some(t) => {
                crate::gradient::rgb_color(crate::gradient::lerp_rgb(t.accent, t.canvas, 0.25))
            }
            None => self.theme.ui(Color::Rgb(0x1b, 0x81, 0xa8)),
        }
    }
}

impl PtyTerminal {
    /// Take the hardware scroll hint emitted by the most recent render pass.
    pub fn take_scroll_hint(&mut self) -> Option<crate::ansi_backend::ScrollHint> {
        self.render_scratch.pending_scroll_hint.take()
    }
}

impl Widget for &mut PtyTerminal {
    fn render(self, area: Rect, buf: &mut Buffer) {
        self.render_scratch.pending_scroll_hint = None;
        let prev_scroll_frame = self.render_scratch.last_scroll_frame.take();
        let surfaces = self.theme.surfaces().is_some() && self.accent.is_none();
        // The first frame cannot hit the cache. On later draws a busy
        // reader also means a miss, never an extra wait just to sample a key.
        let pane_key_opt = (|| {
            let can_cache_pane = area.width > 0
                && area.height > 0
                && self.selection.is_none()
                && self.copy_cursor.is_none()
                && self.search_needle.is_none()
                && self.current_match.is_none()
                && self.annotations.is_empty()
                && self.hints.is_none()
                && self.theme.ambient_glow().is_none();
            if !can_cache_pane {
                return None;
            }
            // Reserve the cells alongside the other first-draw scratch buffers.
            // The next frame can populate them without allocating or taking
            // any cache-only locks on the first draw.
            if self.render_scratch.pane_cache_cells.capacity() == 0 {
                let cells = usize::from(area.width) * usize::from(area.height);
                if cells <= buf.content.len() {
                    self.render_scratch.pane_cache_cells.reserve_exact(cells);
                }
                return None;
            }
            let progress_now = *self.progress.try_lock().ok()?;
            if matches!(progress_now, Some((3, _))) {
                return None;
            }
            let pty_gen_fast = self.pty_output_bytes.load(Ordering::Acquire);
            let trigger_ptr_fast = {
                let triggers = self.triggers.try_lock().ok()?;
                Arc::as_ptr(&triggers) as usize
            };
            let marks_len_fast = self.marks.try_lock().ok()?.len();
            let line_times_len_fast = if self.show_timestamps {
                self.line_times.try_lock().ok()?.len()
            } else {
                0
            };
            // A cold pane needs only the full draw's sample. Fill grid fields
            // below while testing a cache hit, or after rendering on a miss.
            Some(PaneCacheKey {
                area,
                pty_gen: pty_gen_fast,
                display_offset: 0,
                alt_screen: false,
                cursor_visible: false,
                cursor_line: 0,
                cursor_col: 0,
                focused: self.focused,
                focus_gradient: self.focus_gradient,
                theme: self.theme,
                accent: self.accent,
                show_timestamps: self.show_timestamps,
                reveal_redactions: self.reveal_redactions,
                trigger_ptr: trigger_ptr_fast,
                progress: progress_now,
                marks_len: marks_len_fast,
                line_times_len: line_times_len_fast,
                palette: self.palette,
            })
        })();
        if let Some(mut key) = pane_key_opt
            && let Some(cached) = self.render_scratch.pane_cache_key
        {
            let expected_cells = usize::from(area.width) * usize::from(area.height);
            // Compare every non-`term` field BEFORE locking `self.term` so
            // streaming PTY frames (`pty_gen` changed) or focus/area/theme
            // changes never acquire `FairMutex` just to discover a cache miss.
            let non_term_matches = cached.area == key.area
                && cached.pty_gen == key.pty_gen
                && cached.focused == key.focused
                && cached.focus_gradient == key.focus_gradient
                && cached.theme == key.theme
                && cached.accent == key.accent
                && cached.show_timestamps == key.show_timestamps
                && cached.reveal_redactions == key.reveal_redactions
                && cached.trigger_ptr == key.trigger_ptr
                && cached.progress == key.progress
                && cached.marks_len == key.marks_len
                && cached.line_times_len == key.line_times_len
                && cached.palette == key.palette
                && self.render_scratch.pane_cache_badge.as_deref() == self.accent_badge.as_deref()
                && self.render_scratch.pane_cache_cells.len() == expected_cells;
            if non_term_matches {
                let (alt_now, disp_now, cur_vis_now, cur_pt_now, scroll_anchor_now) = {
                    let term = self.term.lock();
                    let alt = term.mode().contains(TermMode::ALT_SCREEN);
                    let disp = term.grid().display_offset();
                    let cur_vis = term.mode().contains(TermMode::SHOW_CURSOR) && self.focused;
                    let cur_pt = term.grid().cursor.point;
                    let anchor = if alt {
                        0
                    } else {
                        self.clock_now(&term) - disp as i64
                    };
                    (alt, disp, cur_vis, cur_pt, anchor)
                };
                key.display_offset = disp_now;
                key.alt_screen = alt_now;
                key.cursor_visible = cur_vis_now;
                key.cursor_line = cur_pt_now.line.0;
                key.cursor_col = cur_pt_now.column.0;
                if cached == key {
                    let w = usize::from(area.width);
                    let buf_area = buf.area;
                    let buf_w = usize::from(buf_area.width);
                    if area.x >= buf_area.x
                        && area.y >= buf_area.y
                        && area.right() <= buf_area.right()
                        && area.bottom() <= buf_area.bottom()
                    {
                        for row in 0..usize::from(area.height) {
                            let dst_start = usize::from(area.y - buf_area.y) * buf_w
                                + row * buf_w
                                + usize::from(area.x - buf_area.x);
                            let src_start = row * w;
                            buf.content[dst_start..dst_start + w].clone_from_slice(
                                &self.render_scratch.pane_cache_cells[src_start..src_start + w],
                            );
                        }
                        self.last_area = area;
                        self.last_inner = self.render_scratch.pane_cache_inner;
                        self.redacted_on_screen = self.render_scratch.pane_cache_redacted;
                        if !alt_now && self.last_inner.height >= 4 {
                            self.render_scratch.last_scroll_frame =
                                Some((self.last_inner, scroll_anchor_now));
                        }
                        return;
                    }
                }
            }
        }

        // A host-accent rule outranks the focus color: a production pane
        // must read as dangerous whether or not it holds focus.
        let block_style = if let Some((r, g, b)) = self.accent {
            Style::default().fg(Color::Rgb(r, g, b))
        } else if self.focused {
            Style::default().fg(self.theme.ui(Color::Rgb(0x4e, 0x9a, 0xff)))
        } else {
            Style::default().fg(Color::DarkGray)
        };
        // The panel group's tab strip already labels this region "TERMINAL", so
        // each pane stays titleless — a bare bordered box, matching VS Code's
        // unlabelled split terminal panes. The border alone frames the pane.
        //
        // The focused pane draws its box in heavy line-drawing glyphs
        // (┏━┓) against the unfocused pane's light ones (┌─┐), so which
        // pane has the keyboard reads at a glance and not only from the
        // border's colour (#470).
        //
        // Weight rather than a second ring: the issue asks for "twice as
        // thick", and a terminal cell is the smallest unit there is, so a
        // literally doubled border means a second box one cell inside the
        // first -- costing the shell a row and a column on every side of
        // every pane. Heavy glyphs give the emphasis for free, which is
        // what iTerm2 and WezTerm do for the same reason.
        //
        // Croft Loch draws no box: the frame is padding on the canvas, every
        // pane's top edge is a hairline under the tab strip, and the focused
        // pane's carries the accent lip. A host accent keeps a full box
        // there too, because a production pane must read as dangerous at a
        // glance.
        let block = if surfaces {
            crate::widgets::surface::pane_block(self.theme.editor_bg())
        } else {
            Block::default()
                .borders(Borders::ALL)
                .border_type(if self.focused {
                    ratatui::widgets::BorderType::Thick
                } else {
                    ratatui::widgets::BorderType::Plain
                })
                .border_style(block_style)
        };
        let inner = block.inner(area);
        block.render(area, buf);
        // Black theme: replace the solid focus border with the orange→green
        // gradient (matching the welcome activity box).
        if surfaces {
            crate::widgets::surface::paint_pane_top(buf, area, self.theme, self.focused);
        } else if self.focused && self.focus_gradient && self.accent.is_none() {
            crate::gradient::paint_gradient_box_heavy(buf, area);
        }
        // Only lock `self.term` for the pre-resize alt-screen check when the
        // timestamps gutter is enabled; otherwise `ts_gutter` is always 0.
        let alt_screen_now = if self.show_timestamps {
            Some(self.term.lock().mode().contains(TermMode::ALT_SCREEN))
        } else {
            None
        };
        let ts_gutter = timestamp_gutter_width(
            self.show_timestamps,
            alt_screen_now.unwrap_or(false),
            inner.width,
        );
        let cols = inner.width.saturating_sub(ts_gutter);
        let rows = inner.height;
        self.last_area = area;
        self.last_inner = Rect {
            width: cols,
            ..inner
        };
        // Re-anchor the selection / copy-cursor to the content they were
        // made on before painting, so the highlight scrolls WITH streaming
        // output instead of sitting at fixed screen rows while text slides
        // underneath (the Claude Code drag-select bug).
        self.rebase_selection();
        // (is_block, bounds): block selections rectangle-test each cell,
        // linear ones use the row-major span. A dormant alt-screen
        // selection paints nothing — its content is scrolled out of the
        // app's view and the frozen coordinates sit over unrelated text; a
        // partially covered one paints only its surviving rows.
        let dormant = self.alt_sel.as_ref().is_some_and(|a| a.dormant);
        let sel_clip = self.alt_sel.as_ref().and_then(|a| a.visible.clone());
        let sel_paint = self.selection.filter(|_| !dormant).map(|s| {
            if s.block {
                (true, s.block_bounds())
            } else {
                (false, s.normalised())
            }
        });

        // The gutter opening or closing re-wraps the rows rather than
        // clipping them, so no text printed before it hides behind it.
        if ts_gutter == self.ts_gutter {
            self.resize(cols, rows);
        } else {
            self.ts_gutter = ts_gutter;
            self.resize_for_gutter(cols, rows);
        }

        // Trigger set snapshot for the highlight pass (cheap Arc clone).
        let trigger_set = self.triggers.lock().unwrap().clone();

        let mut term = self.term.lock();
        let decorations = self.command_decorations_locked(&mut term);
        // Annotation spans at their current grid lines, translated by the
        // scroll clock (same anchor as selections — history growth
        // saturates and froze these in long-lived panes). None while an
        // alt-screen app owns the viewport: the spans name primary-screen
        // rows, and painting them over vim/htop content is chart junk.
        let alt_screen = term.mode().contains(TermMode::ALT_SCREEN);
        let clock_now = self.clock_now(&term);
        let ann_spans: Vec<(i32, u16, u16)> = if alt_screen {
            Vec::new()
        } else {
            self.annotations
                .iter()
                .map(|a| {
                    (
                        a.line_rec - (clock_now - a.clock_rec) as i32,
                        a.start,
                        a.len,
                    )
                })
                .collect()
        };
        let display_offset = term.grid().display_offset();
        let cursor_visible = term.mode().contains(TermMode::SHOW_CURSOR) && self.focused;
        let cursor_point = term.grid().cursor.point;
        // The cursor is in absolute grid coords (Line is 0..rows in alt
        // screen, can wander into negative scrollback in normal screen).
        // Convert to viewport row by adding display_offset (>0 when the
        // user has scrolled up into history).
        let cursor_row_in_viewport = if alt_screen {
            cursor_point.line.0
        } else {
            cursor_point.line.0 + display_offset as i32
        };
        let cursor_col_in_viewport = cursor_point.column.0 as i32;

        // Quick-select hint drift: lines were captured at the set's clock
        // reading; re-base them to now so labels follow their matches
        // through streaming output (the annotation translation, one read
        // per frame).
        let hint_drift: i32 = self
            .hints
            .as_ref()
            .map_or(0, |(c0, _)| (clock_now - c0) as i32);

        // The active find match, re-based to the current clock the same way
        // (its stored line drifts by exactly the rows scrolled since it was
        // anchored, so the bright cell stays glued to its text).
        let active_match: Option<(i32, usize, usize)> = self
            .current_match
            .map(|(c0, l, c, n)| (l - (clock_now - c0) as i32, c, n));

        let reveal_redactions = self.reveal_redactions;
        let pty_gen = self.pty_output_bytes.load(Ordering::Acquire);
        let cache_key = (
            pty_gen,
            display_offset,
            alt_screen,
            reveal_redactions,
            Arc::as_ptr(&trigger_set) as usize,
            cols,
            rows,
        );
        let trig_cache_hit = self.render_scratch.cached_key == Some(cache_key);
        let mut redacted_spans = if trig_cache_hit {
            self.render_scratch.cached_redacted_spans
        } else {
            self.render_scratch.cached_rows.clear();
            if trigger_set.has_highlights() {
                self.render_scratch
                    .cached_rows
                    .resize_with(rows as usize, || None);
            }
            0usize
        };
        // Croft Loch's inks and fills, looked up once per frame for the find
        // highlight's amber tint rather than once per cell.
        let tones = crate::theme::tones(self.theme);
        let grid = term.grid();
        let mut sym_buf = String::new();
        for y in 0..rows {
            // Find matches on this row once, then paint them per cell below.
            // Match positions are char indices in the spacer-skipped row text
            // (the same text the find bar searched); the colmap translates
            // them back to grid columns. 0 = no match, 1 = match, 2 = active.
            let row_line_idx = (y as i32) - (display_offset as i32);
            //
            // Matches are found on the logical line, as the find bar counts
            // them, and each paints the part that falls on this row: a match
            // the soft wrap cut in two lights up on both rows (#1275).
            let row_paint: Option<Vec<u8>> = self.search_needle.as_deref().map(|needle| {
                let (text, colmap) = row_text_and_cols(&term, row_line_idx);
                let (logical, offset, start) = logical_row_span(&term, row_line_idx);
                let row_len = text.chars().count();
                let mut paint = vec![0u8; cols as usize];
                for (mc, ml) in crate::find::line_matches(&logical, self.search_opts, needle) {
                    let (lo, hi) = (mc.max(offset), (mc + ml).min(offset + row_len));
                    if lo >= hi {
                        continue;
                    }
                    let active = active_match == Some((start, mc, ml));
                    for k in lo - offset..hi - offset {
                        if let Some(&col) = colmap.get(k) {
                            paint[col] = if active { 2 } else { 1 };
                        }
                    }
                }
                paint
            });
            // Quick-select hints on this row: 1 = match span, 2 = label cell
            // (the char to draw rides in the parallel vec). Char indices go
            // through the same colmap as the find highlight.
            let hint_paint: Option<(Vec<u8>, Vec<char>)> =
                self.hints.as_ref().and_then(|(_, hints)| {
                    let row_hints: Vec<&HintSpan> = hints
                        .iter()
                        .filter(|h| h.line - hint_drift == row_line_idx)
                        .collect();
                    if row_hints.is_empty() {
                        return None;
                    }
                    let (_text, colmap) = row_text_and_cols(&term, row_line_idx);
                    let mut span = vec![0u8; cols as usize];
                    let mut label = vec!['\0'; cols as usize];
                    for h in row_hints {
                        for k in h.start..h.start + h.len {
                            if let Some(&col) = colmap.get(k) {
                                span[col] = 1;
                            }
                        }
                        if let Some(&start_col) = colmap.get(h.start) {
                            for (j, c) in h.label.chars().skip(h.typed).enumerate() {
                                let col = start_col + j;
                                if col < cols as usize {
                                    span[col] = 2;
                                    label[col] = c;
                                }
                            }
                        }
                    }
                    Some((span, label))
                });
            // Trigger highlights & redactions on this row: cached per viewport
            // generation in `render_scratch.cached_rows` so redraws driven by
            // editor keystrokes skip all row text extraction and regexes.
            if !trig_cache_hit && trigger_set.has_highlights() {
                let scratch = &mut self.render_scratch;
                row_text_and_cols_into(
                    &term,
                    row_line_idx,
                    &mut scratch.row_text,
                    &mut scratch.colmap,
                );
                let mut has_row_trig = false;
                crate::triggers::highlight_spans_into(
                    &scratch.row_text,
                    &trigger_set,
                    &mut scratch.hi_spans,
                );
                if !scratch.hi_spans.is_empty() {
                    scratch.trig_paint.clear();
                    scratch.trig_paint.resize(cols as usize, None);
                    has_row_trig = true;
                    for s in &scratch.hi_spans {
                        let fg = s.fg.map(|(r, g, b)| Color::Rgb(r, g, b));
                        let bg = s.bg.map(|(r, g, b)| Color::Rgb(r, g, b));
                        for k in s.start..s.start + s.len {
                            if let Some(&col) = scratch.colmap.get(k) {
                                scratch.trig_paint[col] = Some(TrigCell {
                                    fg,
                                    bg,
                                    mask: false,
                                });
                            }
                        }
                    }
                }
                // Redaction (#360) is paint-only too: the grid keeps the
                // real text, the cell shows a mask glyph. Counted per span
                // for the status chip; nothing is masked while revealing.
                if !reveal_redactions {
                    // Over the logical line: a secret the soft wrap cut in
                    // two matches on neither row alone.
                    let (logical, offset) = logical_row_text_into(
                        &term,
                        row_line_idx,
                        &scratch.row_text,
                        &mut scratch.logical,
                    );
                    crate::triggers::redact_spans_into(
                        logical,
                        &trigger_set,
                        &mut scratch.redact_spans,
                    );
                    if !scratch.redact_spans.is_empty() {
                        let row_len = scratch.row_text.chars().count();
                        for s in &scratch.redact_spans {
                            let (lo, hi) =
                                (s.start.max(offset), (s.start + s.len).min(offset + row_len));
                            if lo >= hi {
                                continue;
                            }
                            // Counted on the row it starts on, once.
                            if s.start >= offset {
                                redacted_spans += 1;
                            }
                            if !has_row_trig {
                                scratch.trig_paint.clear();
                                scratch.trig_paint.resize(cols as usize, None);
                                has_row_trig = true;
                            }
                            for k in lo - offset..hi - offset {
                                if let Some(&col) = scratch.colmap.get(k) {
                                    let cell = scratch.trig_paint[col].get_or_insert(TrigCell {
                                        fg: None,
                                        bg: None,
                                        mask: false,
                                    });
                                    cell.mask = true;
                                }
                            }
                        }
                    }
                }
                if has_row_trig {
                    scratch.cached_rows[y as usize] = Some(scratch.trig_paint.clone());
                }
            }
            let cached_trig_row = self
                .render_scratch
                .cached_rows
                .get(y as usize)
                .and_then(Option::as_deref);
            let line_idx = row_line_idx;
            let grid_row = &grid[Line(line_idx)];
            for x in 0..cols {
                let cell = &grid_row[Column(x as usize)];
                let mut display_char = cell_glyph(cell.c);
                let mut glyph_overridden = false;
                let mut style = Style::default();
                if let Some(c) = ansi_to_ratatui(cell.fg, &self.palette) {
                    style = style.fg(c);
                }
                if let Some(c) = ansi_to_ratatui(cell.bg, &self.palette) {
                    style = style.bg(c);
                }
                let flags = cell.flags;
                if flags.contains(Flags::BOLD) {
                    style = style.add_modifier(Modifier::BOLD);
                }
                if flags.contains(Flags::ITALIC) {
                    style = style.add_modifier(Modifier::ITALIC);
                }
                // SGR 2 (faint): Claude Code's ghost suggestions and other
                // TUIs de-emphasise text with this; dropping it makes the
                // suggestion read as typed input.
                if flags.contains(Flags::DIM) {
                    style = style.add_modifier(Modifier::DIM);
                }
                if flags.intersects(Flags::ALL_UNDERLINES) {
                    style = style.add_modifier(Modifier::UNDERLINED);
                }
                if flags.contains(Flags::INVERSE) {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                // SGR 9: coding agents strike through finished todo items.
                if flags.contains(Flags::STRIKEOUT) {
                    style = style.add_modifier(Modifier::CROSSED_OUT);
                }
                // SGR 8 (conceal) paints a blank, not just HIDDEN, so the
                // text stays hidden on a host terminal that ignores SGR 8.
                // The grid keeps the real text for copy, as in xterm.
                if flags.contains(Flags::HIDDEN) {
                    style = style.add_modifier(Modifier::HIDDEN);
                    display_char = ' ';
                    glyph_overridden = true;
                }
                // Trigger highlight: the user's per-trigger colours over the
                // matched span. Cursor / selection / find / quick-select all
                // paint after this, so they stay visible on top.
                if let Some(trig_row) = cached_trig_row
                    && let Some(Some(cell)) = trig_row.get(x as usize)
                {
                    if let Some(c) = cell.fg {
                        style = style.fg(c);
                    }
                    if let Some(c) = cell.bg {
                        style = style.bg(c);
                    }
                    if cell.mask {
                        display_char = crate::triggers::MASK;
                        glyph_overridden = true;
                    }
                }
                // Annotated spans: amber + underline, under the cursor /
                // selection / find layers so those still win.
                if ann_spans
                    .iter()
                    .any(|&(l, s0, ln)| l == line_idx && x >= s0 && x < s0 + ln)
                {
                    style = style
                        .fg(self.theme.ui(Color::Rgb(0xe5, 0xc0, 0x7b)))
                        .add_modifier(Modifier::UNDERLINED);
                }
                if cursor_visible
                    && (y as i32) == cursor_row_in_viewport
                    && (x as i32) == cursor_col_in_viewport
                {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                if let Some((block, (sr, sc, er, ec))) = sel_paint
                    && sel_clip.as_ref().is_none_or(|clips| {
                        clips
                            .iter()
                            .any(|&(l, lo, hi)| l == line_idx && x >= lo && x <= hi)
                    })
                    && if block {
                        cell_in_block_selection(line_idx, x, sr, sc, er, ec)
                    } else {
                        cell_in_selection(line_idx, x, sr, sc, er, ec)
                    }
                {
                    style = style.bg(self.theme.ui(Color::Rgb(0x26, 0x4f, 0x78)));
                }
                // Find highlight: muted amber on every occurrence, bright
                // orange on the active match (VS Code's find colours). Croft
                // Loch tints the cell's own background amber instead, as the
                // editor does, keeping the program's ink where it reads.
                if let Some(paint) = row_paint.as_ref() {
                    match (paint.get(x as usize), tones) {
                        (Some(&mark @ (1 | 2)), Some(t)) => {
                            style = crate::widgets::surface::match_style(
                                style,
                                t,
                                self.theme,
                                mark == 2,
                            );
                        }
                        (Some(1), None) => {
                            style = style
                                .fg(Color::Black)
                                .bg(self.theme.ui(Color::Rgb(0xff, 0xd7, 0x4a)))
                                .add_modifier(Modifier::BOLD);
                        }
                        (Some(2), None) => {
                            style = style
                                .fg(Color::Black)
                                .bg(self.theme.ui(Color::Rgb(0xff, 0x8c, 0x2a)))
                                .add_modifier(Modifier::BOLD);
                        }
                        _ => {}
                    }
                }
                // Quick-select: matched spans turn green, label cells overlay
                // black-on-gold and replace the glyph underneath (WezTerm's
                // quick-select colours).
                if let Some((span, labels)) = hint_paint.as_ref() {
                    match span.get(x as usize) {
                        Some(1) => {
                            style = style
                                .fg(self.theme.ui(Color::Rgb(0x66, 0xcc, 0x66)))
                                .add_modifier(Modifier::BOLD);
                        }
                        Some(2) => {
                            if let Some(&lc) = labels.get(x as usize)
                                && lc != '\0'
                            {
                                display_char = lc;
                                glyph_overridden = true;
                            }
                            style = Style::default()
                                .fg(Color::Black)
                                .bg(self.theme.ui(Color::Rgb(0xff, 0xd7, 0x4a)))
                                .add_modifier(Modifier::BOLD);
                        }
                        _ => {}
                    }
                }
                // Copy-mode cursor: a green modal block, painted last so the
                // caret stays visible over selection / find / trigger paint.
                if let Some((cl, cc)) = self.copy_cursor
                    && line_idx == cl
                    && x == cc
                {
                    style = Style::default()
                        .fg(Color::Black)
                        .bg(self.theme.ui(Color::Rgb(0x66, 0xcc, 0x66)))
                        .add_modifier(Modifier::BOLD);
                }
                let target_x = inner.x + x;
                let target_y = inner.y + y;
                let target = &mut buf[(target_x, target_y)];
                // Preserve combining marks stored in `cell.zerowidth()` (#1046)
                // unless the glyph was masked, concealed, or replaced by a hint.
                if !glyph_overridden
                    && let Some(marks) = cell.zerowidth()
                    && !marks.is_empty()
                {
                    sym_buf.clear();
                    sym_buf.push(display_char);
                    for &m in marks {
                        if !m.is_control() {
                            sym_buf.push(m);
                        }
                    }
                    target.set_symbol(&sym_buf);
                } else {
                    let mut tmp = [0u8; 4];
                    target.set_symbol(display_char.encode_utf8(&mut tmp));
                }
                target.set_style(style);
            }
        }
        // Snapshot the minimal grid-dependent state needed by timestamps and
        // sticky command headers, then drop `term` immediately so progress
        // painting, `localtime_r`, decoration painting, and the pane-cache
        // cell copy do not hold the PTY reader's `FairMutex`.
        let skip_ts_rows: Vec<bool> = if ts_gutter > 0 && !alt_screen {
            let mut skip = vec![false; rows as usize];
            for (y, flag) in skip.iter_mut().enumerate() {
                let row_line_idx = (y as i32) - (display_offset as i32);
                if row_line_idx > cursor_point.line.0 {
                    *flag = (0..cols).all(|col| {
                        let ch =
                            term.grid()[Point::new(Line(row_line_idx), Column(col as usize))].c;
                        ch == ' ' || ch == '\0'
                    });
                }
            }
            skip
        } else {
            Vec::new()
        };
        let sticky_header_text: Option<String> = if display_offset > 0
            && !alt_screen
            && rows > 0
            && inner.width > 4
        {
            let top_row = -(display_offset as i32);
            let cols_last = term.columns().saturating_sub(1);
            decorations
                .iter()
                .find(|d| d.line < top_row && d.output_start <= top_row && top_row < d.output_end)
                .and_then(|d| {
                    let (l, c) = d.input?;
                    (d.output_start > l).then(|| {
                        extract_visible_selection_text(&term, l, c, d.output_start - 1, cols_last)
                    })
                })
                .or_else(|| {
                    let ms = self.marks.lock().unwrap();
                    let running = ms.last().is_some_and(|m| {
                        matches!(m.kind, crate::shell_integration::OscEvent::CommandStart)
                    });
                    if !running {
                        return None;
                    }
                    let last = ms.last().unwrap();
                    let c_line = last.line_rec - (clock_now - last.clock_rec) as i32;
                    (c_line < top_row).then(|| last_command_input_text(&term, &ms, clock_now).0)
                })
                .filter(|t| !t.trim().is_empty())
        } else {
            None
        };
        let scroll_anchor = if !alt_screen {
            clock_now - display_offset as i64
        } else {
            0
        };
        drop(term);

        if !trig_cache_hit {
            self.render_scratch.cached_key = Some(cache_key);
            self.render_scratch.cached_redacted_spans = redacted_spans;
        }
        self.redacted_on_screen = redacted_spans;
        // OSC 9;4 progress gauge along the bottom border (Ghostty/WezTerm
        // parity): a fill in the state's colour over the border glyphs —
        // blue normal, red error, yellow warning — and a sweeping segment
        // while indeterminate. Border cells are croft chrome, so no program
        // content is ever covered (same contract as the decoration dots).
        if let Some((state, pct)) = *self.progress.lock().unwrap()
            && area.height >= 2
            && inner.width > 0
        {
            let w = inner.width as u32;
            let (fill_from, fill_len) = if state == 3 {
                // Indeterminate: a ~fifth-width segment sweeping left to
                // right, phased off the wall clock so each frame advances.
                let seg = (w / 5).max(1);
                let span = (w - seg).max(1);
                let ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u32)
                    .unwrap_or(0);
                ((ms / 80) % span, seg)
            } else {
                (0, w * u32::from(pct.min(100)) / 100)
            };
            let color = match state {
                2 => self.theme.ui(Color::Rgb(0xf1, 0x4c, 0x4c)),
                4 => self.theme.ui(Color::Rgb(0xe5, 0xc0, 0x7b)),
                _ => self.quiet_ok_ink(),
            };
            let by = area.y + area.height - 1;
            // The fill glyph has to be HEAVIER than the border it sits on,
            // or the gauge reads as full (#470): a focused pane's border is
            // already `━`, so painting `━` over it leaves only colour to
            // distinguish filled from unfilled -- and the focused pane is
            // the one most likely to be running the build being measured.
            // `═` against a heavy border is the same trick `━` plays
            // against a light one.
            // Croft Loch has no border to outweigh: a quarter block sits on
            // the frame row's floor, heavier than the hairline seam there.
            let fill_glyph = if surfaces {
                "\u{2582}"
            } else if self.focused {
                "═"
            } else {
                "━"
            };
            for i in 0..fill_len.min(w) {
                let x = inner.x + (fill_from + i) as u16;
                let cell = &mut buf[(x, by)];
                cell.set_symbol(fill_glyph);
                cell.set_style(Style::default().fg(color));
            }
        }
        // Timestamps gutter (#953): reserve a dedicated right-hand gutter
        // (`inner.width - cols == ts_gutter`) so the PTY wraps at `cols` and
        // `HH:MM:SS` / `⚠ HH:MM:SS` never paints over the tail of full-width
        // output. Blank rows below the live cursor (e.g. after `clear`) skip
        // stale arrival stamps.
        if ts_gutter > 0 && !alt_screen {
            let gutter_x = inner.x + cols;
            let gutter_base = if surfaces {
                Style::default().bg(self.theme.editor_bg())
            } else {
                Style::default()
            };
            for y in 0..rows {
                for gx in gutter_x..inner.x + inner.width {
                    let cell = &mut buf[(gx, inner.y + y)];
                    cell.set_symbol(" ");
                    cell.set_style(gutter_base);
                }
            }
            // Snapshot timestamps under `line_times` only, then format via
            // stack-allocated `hhmmss_bytes` with zero heap allocations.
            let lt = self.line_times.lock().unwrap();
            for y in 0..rows {
                if skip_ts_rows[y as usize] {
                    continue;
                }
                let row_line_idx = (y as i32) - (display_offset as i32);
                let abs = clock_now + row_line_idx as i64;
                let Some(&ms) = lt.get(&abs) else { continue };
                let prev = lt.range(..abs).next_back().map(|(_, &v)| v);
                let stalled = prev.is_some_and(|p| ms.saturating_sub(p) >= STALL_GAP_MS);
                let tw: u16 = if stalled { 10 } else { 8 };
                if tw > ts_gutter {
                    continue;
                }
                let x0 = (inner.x + inner.width - tw).max(gutter_x);
                let fg = if stalled {
                    self.theme.ui(Color::Rgb(0xe5, 0xc0, 0x7b))
                } else {
                    self.theme.ui(Color::Rgb(0x5b, 0x64, 0x72))
                };
                let style = gutter_base.fg(fg);
                let mut col = x0;
                if stalled {
                    buf[(col, inner.y + y)]
                        .set_symbol("\u{26a0}")
                        .set_style(style);
                    buf[(col + 1, inner.y + y)].set_symbol(" ").set_style(style);
                    col += 2;
                }
                let bytes = hhmmss_bytes(ms);
                for (j, &b) in bytes.iter().enumerate() {
                    let s = [b];
                    // SAFETY: `hhmmss_bytes` emits only ASCII digits, `:` or `-`.
                    let sym = unsafe { std::str::from_utf8_unchecked(&s) };
                    buf[(col + j as u16, inner.y + y)]
                        .set_symbol(sym)
                        .set_style(style);
                }
            }
        }
        // Host-accent badge watermark: the rule's badge text, dim in the
        // accent color, parked at the pane's top-right (under the sticky
        // header, over content — it is a warning, that is the point).
        if let (Some((r, g, b)), Some(badge)) = (self.accent, self.accent_badge.as_deref())
            && !badge.is_empty()
        {
            let bw = badge.chars().count() as u16;
            if bw + 2 < inner.width {
                let x0 = inner.x + inner.width - bw - 1;
                for (j, c) in badge.chars().enumerate() {
                    let cell = &mut buf[(x0 + j as u16, inner.y)];
                    let mut tmpc = [0u8; 4];
                    cell.set_symbol(c.encode_utf8(&mut tmpc));
                    cell.set_style(
                        Style::default()
                            .fg(Color::Rgb(r, g, b))
                            .add_modifier(Modifier::DIM | Modifier::BOLD),
                    );
                }
            }
        }
        // Sticky command header (Warp): when the viewport is scrolled so its
        // top row falls inside one command's output while that command's
        // prompt sits above the view, the typed command pins to the pane's
        // top row with the scroll depth. Finished commands resolve through
        // the decoration spans; the still-running one through the newest
        // CommandStart mark. Unpins the instant the top row leaves the span.
        if let Some(text) = sticky_header_text {
            // Croft Loch pins the command on the raised surface in body
            // text, the scroll depth muted: a quiet card, not a banner.
            let tones = crate::theme::tones(self.theme);
            let bg = tones.map_or(self.theme.ui(Color::Rgb(0x25, 0x2b, 0x36)), |t| t.raised());
            let command_style = match tones {
                Some(t) => Style::default().fg(t.text()).bg(bg),
                None => Style::default()
                    .fg(self.theme.ui(Color::Rgb(0xec, 0xf0, 0xf4)))
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            };
            let depth_fg = tones.map_or(self.theme.ui(Color::Rgb(0x8b, 0x93, 0xa1)), |t| t.muted());
            for x in 0..inner.width {
                let cell = &mut buf[(inner.x + x, inner.y)];
                cell.set_symbol(" ");
                cell.set_style(Style::default().bg(bg));
            }
            // A multi-row command (soft-wrapped or a quoted/heredoc
            // newline) arrives with its rows joined by '\n'; a cell must
            // never hold ANY control char, so the whole class maps to
            // spaces, not just the row join.
            let label: String = format!("\u{25b6} {}", text.trim())
                .chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect();
            let max_w = inner.width.saturating_sub(2) as usize;
            let (xw, _) = buf.set_stringn(inner.x + 1, inner.y, &label, max_w, command_style);
            let right = format!(" \u{2191} {display_offset} ");
            let rw = right.chars().count() as u16;
            if xw + rw < inner.x + inner.width {
                let x0 = inner.x + inner.width - rw;
                for (j, ch) in right.chars().enumerate() {
                    let cell = &mut buf[(x0 + j as u16, inner.y)];
                    let mut tmpc = [0u8; 4];
                    cell.set_symbol(ch.encode_utf8(&mut tmpc));
                    cell.set_style(Style::default().fg(depth_fg).bg(bg));
                }
            }
        }
        // Command decorations: a VS Code-style dot on the left border at
        // each finished command's prompt row — blue for success, red for a
        // non-zero exit. Normal screen only; an alt-screen app owns the
        // viewport and has no prompts.
        if !alt_screen {
            for d in &decorations {
                let vp = d.line + display_offset as i32;
                if (0..rows as i32).contains(&vp) {
                    let ok = d.exit.unwrap_or(0) == 0;
                    let cell = &mut buf[(area.x, inner.y + vp as u16)];
                    cell.set_symbol("●");
                    cell.set_style(Style::default().fg(if ok {
                        self.quiet_ok_ink()
                    } else {
                        self.theme.ui(Color::Rgb(0xf1, 0x4c, 0x4c))
                    }));
                }
            }
            if self.last_inner.height >= 4 && self.theme.ambient_glow().is_none() {
                if let Some((prev_rect, prev_anchor)) = prev_scroll_frame
                    && prev_rect == self.last_inner
                    && prev_anchor != scroll_anchor
                {
                    let delta = (scroll_anchor - prev_anchor)
                        .clamp(i32::MIN as i64, i32::MAX as i64)
                        as i32;
                    self.render_scratch.pending_scroll_hint =
                        Some(crate::ansi_backend::ScrollHint {
                            rect: self.last_inner,
                            delta,
                        });
                }
                self.render_scratch.last_scroll_frame = Some((self.last_inner, scroll_anchor));
            }
        }
        // Snapshot the rendered pane cells into the retained pane cache if this
        // render was cache-eligible and no newer PTY bytes arrived mid-render.
        let alt_screen_matches = alt_screen_now.is_none_or(|a| a == alt_screen);
        if let Some(mut key) = pane_key_opt
            && alt_screen_matches
        {
            // Re-stamp with the post-lock values (e.g. if `resize` ran above).
            key.pty_gen = pty_gen;
            key.display_offset = display_offset;
            key.alt_screen = alt_screen;
            key.cursor_visible = cursor_visible;
            key.cursor_line = cursor_point.line.0;
            key.cursor_col = cursor_point.column.0;
            key.trigger_ptr = Arc::as_ptr(&trigger_set) as usize;
            let buf_area = buf.area;
            if area.x >= buf_area.x
                && area.y >= buf_area.y
                && area.right() <= buf_area.right()
                && area.bottom() <= buf_area.bottom()
            {
                let w = usize::from(area.width);
                let h = usize::from(area.height);
                let buf_w = usize::from(buf_area.width);
                let total = w * h;
                if self.render_scratch.pane_cache_cells.len() != total {
                    self.render_scratch
                        .pane_cache_cells
                        .resize(total, ratatui::buffer::Cell::default());
                }
                for row in 0..h {
                    let src_start = usize::from(area.y - buf_area.y) * buf_w
                        + row * buf_w
                        + usize::from(area.x - buf_area.x);
                    let dst_start = row * w;
                    self.render_scratch.pane_cache_cells[dst_start..dst_start + w]
                        .clone_from_slice(&buf.content[src_start..src_start + w]);
                }
                self.render_scratch.pane_cache_key = Some(key);
                if self.render_scratch.pane_cache_badge.as_deref() != self.accent_badge.as_deref() {
                    self.render_scratch.pane_cache_badge = self.accent_badge.clone();
                }
                self.render_scratch.pane_cache_inner = self.last_inner;
                self.render_scratch.pane_cache_redacted = self.redacted_on_screen;
            }
        } else {
            self.render_scratch.pane_cache_key = None;
        }
    }
}

pub(super) type TrigRowPaint = Vec<Option<TrigCell>>;
