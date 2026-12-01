//! Search/result list rendering.
//!
//! Owns the result list itself, including the favorites divider and per-row
//! hit-testing. Selection state lives in the engine; this view only renders it.

use crate::visual::{MONO, ROW_HEIGHT, ScrollThumb, highlight, section};
use crate::*;

const LIST_INSET: f32 = 8.;
const ROW_PADDING: f32 = 10.;
const ROW_GAP: f32 = 12.;
const ARTWORK_SIZE: f32 = 30.;
const CATEGORY_WIDTH: f32 = 80.;
const ALIAS_WIDTH: f32 = 92.;

impl Launcher {
    /// Empty-query ranking already puts all pinned commands first.
    fn favorite_count(&self) -> usize {
        if !self.engine.query().is_empty() {
            return 0;
        }
        self.engine
            .results()
            .partition_point(|command| self.engine.signals().is_favorite(&command.id))
    }

    pub(crate) fn results_slot(&self, index: usize) -> usize {
        let favorites = self.favorite_count();
        index
            + usize::from(
                favorites > 0 && favorites < self.engine.results().len() && index >= favorites,
            )
    }

    pub(crate) fn render_results(&self, palette: Palette, cx: &Context<Self>) -> impl IntoElement {
        let count = self.engine.results().len();
        let favorites = self.favorite_count();
        let show_divider = favorites > 0 && favorites < count;
        let has_query = !self.engine.query().is_empty();
        let heading = if has_query {
            "Search Results"
        } else if favorites > 0 {
            "Favorites"
        } else {
            "Applications & Commands"
        };
        let list = uniform_list(
            "results",
            count + usize::from(show_divider),
            cx.processor(move |this, range: std::ops::Range<usize>, window, cx| {
                range
                    .map(|slot| {
                        if show_divider && slot == favorites {
                            return div()
                                .h(px(ROW_HEIGHT))
                                .flex()
                                .items_end()
                                .child(section("Applications & Commands", palette))
                                .into_any_element();
                        }
                        let index = slot - usize::from(show_divider && slot > favorites);
                        this.result_row(index, palette, window, cx)
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .with_decoration(ScrollThumb(palette.scrollbar))
        .size_full();
        #[cfg(feature = "upstream-candidate")]
        let list = list.track_scroll(&self.scroll);
        #[cfg(not(feature = "upstream-candidate"))]
        let list = list.track_scroll(self.scroll.clone());

        let results = div()
            .id("results-list")
            .size_full()
            .flex()
            .flex_col()
            .p(px(LIST_INSET));
        #[cfg(feature = "upstream-candidate")]
        let results = results
            .role(Role::List)
            .aria_label("Search results")
            .aria_size_of_set(count);
        results
            .child(section(heading, palette).when(has_query, |el| {
                el.child(format!(
                    "{count} {}",
                    if count == 1 { "result" } else { "results" }
                ))
            }))
            .child(div().flex_1().min_h_0().child(list))
    }

    fn result_row(
        &self,
        index: usize,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = palette.theme;
        let command = &self.engine.results()[index];
        let selected = self.engine.selected_index() == Some(index);
        let command_id = command.id.clone();
        let hover_id = command_id.clone();
        let token = self.engine.query_token();
        let pinned = self.engine.signals().is_favorite(&command.id);
        let presentation = result_presentation::command(command);
        let artwork = self.result_artwork(command, ARTWORK_SIZE, palette, window, cx);
        // GPUI 0.2 measures nowrap text before the flex column's width
        // resolves. Give both lines a definite width for ellipsis measurement.
        let reserved = 2.
            + 2. * (LIST_INSET + ROW_PADDING + ROW_GAP)
            + ARTWORK_SIZE
            + CATEGORY_WIDTH
            + if command.alias.is_some() {
                ALIAS_WIDTH + 8.
            } else {
                0.
            }
            + if pinned { 14. + 8. } else { 0. };
        let text_width = (window.viewport_size().width - px(reserved)).max(px(0.));
        let title = command.title.clone();
        let subtitle = command.subtitle.clone().unwrap_or_default();
        #[cfg(feature = "upstream-candidate")]
        let label = if subtitle.is_empty() {
            title.clone()
        } else {
            format!("{title}. {subtitle}")
        };
        let row = div()
            .id(SharedString::from(format!("result-body:{command_id}")))
            .size_full()
            .flex()
            .items_center()
            .line_height(px(20.))
            .gap(px(ROW_GAP))
            .px(px(ROW_PADDING))
            .rounded(px(8.))
            .when(selected, |el| el.bg(theme.surface_raised))
            .hover(|el| el.bg(palette.hover))
            .cursor_pointer()
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.panel.is_none()
                    && !this.is_composing(cx)
                    && this.engine.query_token() == token
                    && this.engine.selected_index() != Some(index)
                    && this
                        .engine
                        .results()
                        .get(index)
                        .is_some_and(|row| row.id == hover_id)
                    && this.engine.select_index(index)
                {
                    #[cfg(feature = "upstream-candidate")]
                    {
                        this.selection_announcement = None;
                    }
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _event, window, cx| {
                if this.panel.is_some()
                    || this.is_composing(cx)
                    || this.engine.query_token() != token
                {
                    return;
                }
                if let Some(current) = this
                    .engine
                    .results()
                    .iter()
                    .position(|command| command.id == command_id)
                {
                    this.engine.select_index(current);
                    #[cfg(feature = "upstream-candidate")]
                    if matches!(_event, gpui::ClickEvent::Keyboard(_)) {
                        // UIA SelectionItem.Select is delivered as a keyboard click.
                        this.announce_selection();
                        compat::focus(window, &this.input.focus_handle(cx), cx);
                        cx.notify();
                        return;
                    }
                    this.execute_primary(window, cx);
                }
            }))
            .child(artwork)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .line_height(px(17.))
                    .child(
                        div()
                            .w(text_width)
                            .min_w_0()
                            .truncate()
                            .text_size(px(14.))
                            .child(highlight(title, self.engine.query(), palette.accent_text)),
                    )
                    .when(!subtitle.is_empty(), |el| {
                        el.child(
                            div()
                                .w(text_width)
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.))
                                .text_color(palette.subtle)
                                .child(subtitle),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .text_size(px(12.))
                    .text_color(palette.subtle)
                    .when(pinned, |el| el.child(icon(Icon::Pin, 14., theme.accent)))
                    .when_some(command.alias.clone(), |el, alias| {
                        el.child(
                            div()
                                .h(px(20.))
                                .px(px(6.))
                                .rounded(px(5.))
                                .bg(palette.key)
                                .font_family(MONO)
                                .text_size(px(11.))
                                .line_height(px(20.))
                                .max_w(px(ALIAS_WIDTH))
                                .truncate()
                                .child(alias),
                        )
                    })
                    .child(
                        div()
                            .w(px(CATEGORY_WIDTH))
                            .text_right()
                            .child(presentation.category),
                    ),
            );
        #[cfg(feature = "upstream-candidate")]
        let row = row
            .role(Role::ListItem)
            .aria_label(label)
            .aria_selected(selected)
            .aria_position_in_set(index);
        div()
            .id(SharedString::from(format!("result-row:{}", command.id)))
            .h(px(ROW_HEIGHT))
            .child(row)
    }
}
