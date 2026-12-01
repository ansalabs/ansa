//! Multiline layout for the form variant of TextInput.

use super::*;
use gpui::ScrollWheelEvent;

#[derive(Default)]
pub(super) struct Document {
    rows: usize,
    pub(super) fill: bool,
    viewport_rows: usize,
    top: usize,
    left: Pixels,
    caret: Option<usize>,
    layout: Vec<VisualLine>,
}

struct VisualLine {
    start: usize,
    bounds: Bounds<Pixels>,
    text: ShapedLine,
}

impl Document {
    pub(super) fn set_rows(&mut self, rows: usize) {
        *self = Self {
            rows,
            ..Self::default()
        };
    }

    pub(super) fn multiline(&self) -> bool {
        self.rows > 1
    }

    pub(super) fn rows(&self) -> usize {
        self.rows.max(1)
    }

    pub(super) fn reset(&mut self) {
        let fill = self.fill;
        self.set_rows(self.rows);
        self.fill = fill;
    }

    pub(super) fn index_at(&self, point: Point<Pixels>) -> Option<usize> {
        let line = self
            .layout
            .iter()
            .find(|line| point.y < line.bounds.bottom())
            .or_else(|| self.layout.last())?;
        Some(line.start + line.text.closest_index_for_x(point.x - line.bounds.left()))
    }

    pub(super) fn bounds_at(&self, range: Range<usize>) -> Option<Bounds<Pixels>> {
        let line = self
            .layout
            .iter()
            .find(|line| (line.start..=line.start + line.text.len()).contains(&range.start))?;
        let start = line.text.x_for_index(range.start - line.start);
        let end = line
            .text
            .x_for_index((range.end - line.start).min(line.text.len()));
        Some(Bounds::from_corners(
            point(line.bounds.left() + start, line.bounds.top()),
            point(line.bounds.left() + end, line.bounds.bottom()),
        ))
    }
}

impl TextInput {
    pub(super) fn insert_line_break(
        &mut self,
        _: &LineBreak,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_composing() {
            self.replace_text_in_range(None, "\n", window, cx);
        }
    }

    pub(super) fn move_up(&mut self, _: &LineUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_line(-1, false, cx);
    }

    pub(super) fn move_down(&mut self, _: &LineDown, _: &mut Window, cx: &mut Context<Self>) {
        self.move_line(1, false, cx);
    }

    pub(super) fn select_up(&mut self, _: &SelectLineUp, _: &mut Window, cx: &mut Context<Self>) {
        self.move_line(-1, true, cx);
    }

    pub(super) fn select_down(
        &mut self,
        _: &SelectLineDown,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_line(1, true, cx);
    }

    fn move_line(&mut self, direction: isize, select: bool, cx: &mut Context<Self>) {
        use unicode_segmentation::UnicodeSegmentation;

        let text = self.model.content();
        let cursor = self.model.cursor_offset();
        let starts = line_starts(text);
        let current = starts.partition_point(|start| *start <= cursor) - 1;
        let line = current
            .saturating_add_signed(direction)
            .min(starts.len() - 1);
        if line == current {
            return;
        }
        let column = text[starts[current]..cursor].graphemes(true).count();
        let next = line_text(text, starts[line]);
        let offset = next
            .grapheme_indices(true)
            .nth(column)
            .map_or(next.len(), |(index, _)| index);
        if select {
            self.select_to(starts[line] + offset, cx);
        } else {
            self.move_to(starts[line] + offset, cx);
        }
    }

    pub(super) fn scroll_document(
        &mut self,
        event: &ScrollWheelEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let height = px(self.line_height);
        let delta = event.delta.pixel_delta(height).y / height;
        let max_top = self
            .model
            .content()
            .split('\n')
            .count()
            .saturating_sub(self.document.viewport_rows.max(1));
        let top = self
            .document
            .top
            .saturating_add_signed((-delta).round() as isize)
            .min(max_top);
        if top != self.document.top {
            self.document.top = top;
            cx.stop_propagation();
            cx.notify();
        }
    }
}

fn line_starts(text: &str) -> Vec<usize> {
    std::iter::once(0)
        .chain(text.match_indices('\n').map(|(index, _)| index + 1))
        .collect()
}

fn line_text(text: &str, start: usize) -> &str {
    let tail = &text[start..];
    tail.split_once('\n')
        .map_or(tail, |(line, _)| line.strip_suffix('\r').unwrap_or(line))
}

pub(super) struct DocumentElement(pub(super) Entity<TextInput>);

pub(super) struct PreparedDocument {
    top: usize,
    left: Pixels,
    caret: usize,
    rows: usize,
    lines: Vec<VisualLine>,
    selection: Vec<PaintQuad>,
    cursor: Option<PaintQuad>,
}

impl IntoElement for DocumentElement {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for DocumentElement {
    type RequestLayoutState = ();
    type PrepaintState = PreparedDocument;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        let document = &self.0.read(cx).document;
        style.size.height = if document.fill {
            relative(1.0).into()
        } else {
            (window.line_height() * document.rows() as f32).into()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> PreparedDocument {
        let input = self.0.read(cx);
        let text = input.model.content();
        let caret = input.model.cursor_offset();
        let selection = input.model.selected_range();
        let marked = input.model.marked_range();
        let starts = line_starts(text);
        let caret_row = starts.partition_point(|start| *start <= caret) - 1;
        let height = window.line_height();
        let rows = if input.document.fill {
            ((bounds.size.height / height).floor() as usize).max(1)
        } else {
            input.document.rows()
        };
        let style = window.text_style();
        let reveal_caret =
            input.document.caret != Some(caret) || input.document.viewport_rows != rows;
        let mut top = input.document.top.min(starts.len().saturating_sub(rows));
        if reveal_caret {
            top = top.min(caret_row).max((caret_row + 1).saturating_sub(rows));
        }
        let mut prepared = PreparedDocument {
            top,
            left: input.document.left,
            caret,
            rows,
            lines: Vec::new(),
            selection: Vec::new(),
            cursor: None,
        };

        for (row, &start) in starts.iter().enumerate().skip(top).take(rows) {
            let line = line_text(text, start);
            let end = start + line.len();
            let display = if text.is_empty() {
                input.placeholder.clone()
            } else {
                line.to_owned().into()
            };
            let run = TextRun {
                len: display.len(),
                font: style.font(),
                color: if text.is_empty() {
                    input.theme.muted_text
                } else {
                    input.theme.text
                },
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let runs = if let Some(marked) = &marked
                && marked.start < end
                && marked.end > start
            {
                let from = marked.start.max(start) - start;
                let to = marked.end.min(end) - start;
                vec![
                    TextRun {
                        len: from,
                        ..run.clone()
                    },
                    TextRun {
                        len: to - from,
                        underline: Some(UnderlineStyle {
                            color: Some(input.theme.accent),
                            thickness: px(1.),
                            wavy: false,
                        }),
                        ..run.clone()
                    },
                    TextRun {
                        len: line.len() - to,
                        ..run
                    },
                ]
            } else {
                vec![run]
            };
            let shaped = window
                .text_system()
                .shape_line(display, px(input.text_size), &runs, None);
            if row == caret_row && reveal_caret {
                let x = shaped.x_for_index(caret.min(end) - start);
                prepared.left = prepared
                    .left
                    .min(x)
                    .max(x - (bounds.size.width - px(4.)).max(px(0.)));
            }
            let line_bounds = Bounds::new(
                point(bounds.left(), bounds.top() + height * (row - top) as f32),
                size(bounds.size.width, height),
            );
            prepared.lines.push(VisualLine {
                start,
                bounds: line_bounds,
                text: shaped,
            });
        }
        for (row, line) in prepared.lines.iter_mut().enumerate() {
            line.bounds.origin.x -= prepared.left;
            let start = line.start;
            let end = start + line_text(text, start).len();
            let x = |offset: usize| {
                line.bounds.left() + line.text.x_for_index(offset.clamp(start, end) - start)
            };
            let region = |left, right| {
                Bounds::from_corners(
                    point(left, line.bounds.top()),
                    point(right, line.bounds.bottom()),
                )
            };
            if selection.is_empty() && row + top == caret_row {
                prepared.cursor = Some(fill(
                    region(x(caret), x(caret) + px(2.)),
                    input.theme.accent,
                ));
            } else if selection.start <= end && selection.end > start && !selection.is_empty() {
                let right = x(selection.end) + if selection.end > end { px(5.) } else { px(0.) };
                let left = x(selection.start);
                prepared.selection.push(fill(
                    region(left.min(right), left.max(right)),
                    input.theme.selection,
                ));
            }
        }
        prepared
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        prepared: &mut PreparedDocument,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.0.read(cx).focus_handle.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.0.clone()), cx);
        for quad in prepared.selection.drain(..) {
            window.paint_quad(quad);
        }
        for line in &prepared.lines {
            #[cfg(not(feature = "upstream-candidate"))]
            let result = line
                .text
                .paint(line.bounds.origin, window.line_height(), window, cx);
            #[cfg(feature = "upstream-candidate")]
            let result = line.text.paint(
                line.bounds.origin,
                window.line_height(),
                gpui::TextAlign::Left,
                None,
                window,
                cx,
            );
            result.expect("text paint should not fail");
        }
        if focus.is_focused(window)
            && let Some(cursor) = prepared.cursor.take()
        {
            window.paint_quad(cursor);
        }
        self.0.update(cx, |input, _| {
            input.document.top = prepared.top;
            input.document.left = prepared.left;
            input.document.caret = Some(prepared.caret);
            input.document.viewport_rows = prepared.rows;
            input.document.layout = std::mem::take(&mut prepared.lines);
        });
    }
}
