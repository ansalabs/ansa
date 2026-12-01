//! Snippet collection and content preview.

use crate::collection_surface as ui;
use crate::feature_mode::{FeatureMode, SnippetMenuAction};
use crate::visual::{Icon, Palette};
use crate::*;
use gpui::{AnyElement, Div, px};

pub(crate) fn body(launcher: &Launcher, palette: Palette, cx: &mut Context<Launcher>) -> Div {
    let Some(FeatureMode::Snippets(mode)) = launcher.local.mode.as_ref() else {
        return div();
    };
    let body = if let Some(selected) = mode.selected_row() {
        let rows = mode.rows().iter().enumerate().map(|(index, row)| {
            let id = row.id.clone();
            ui::row(
                index,
                mode.selected() == index,
                result_presentation::feature(ansa_domain::SearchRole::Snippet).glyph,
                (&row.name, &row.preview),
                palette,
                launcher,
                cx,
            )
            .when_some(row.keyword.as_ref(), |el, keyword| {
                el.child(ui::badge(keyword.clone(), palette))
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_feature_row(index, cx);
                this.focus_feature_search(window, cx);
                this.insert_snippet_and_close(&id, window, cx);
                cx.notify();
            }))
        });
        ui::split(
            ui::list(
                "Snippets",
                mode.rows().len(),
                &launcher.collection_scroll,
                palette,
                rows,
            ),
            preview(selected, palette),
        )
    } else if let Some(state) = ui::library_state(launcher, true, palette) {
        state
    } else if mode.all_rows().is_empty() {
        ui::empty(
            result_presentation::feature(ansa_domain::SearchRole::Snippets).glyph,
            "No snippets yet",
            "Save frequently used text, replies, signatures, and templates for instant access.",
            palette,
        )
        .child(ui::create_button(launcher, true, palette, cx))
    } else {
        ui::empty(
            Icon::Search,
            "No matching snippets",
            "Try a different name, keyword, or tag.",
            palette,
        )
    };
    body.relative()
        .when_some(launcher.local.snippet_menu, |el, selected| {
            el.child(ui::dismiss_actions_layer(cx))
                .child(actions(launcher, selected, palette, cx))
        })
}

fn preview(row: &crate::views::snippets::SnippetRow, palette: Palette) -> Div {
    let body = &row.body;
    let lines = body.split('\n').count();
    let characters = body.chars().count();
    div()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .child(ui::heading(Icon::Doc, &row.name, palette))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(ui::section("Snippet content", palette))
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.subtle)
                        .child(format!("{lines} lines · {characters} characters")),
                ),
        )
        .child(
            div()
                .id(gpui::SharedString::from(format!(
                    "snippet-content:{}",
                    row.id
                )))
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .rounded(px(8.))
                .border_1()
                .border_color(palette.line)
                .bg(palette.theme.surface)
                .p_3()
                .text_sm()
                .line_height(px(21.))
                .child(body.clone()),
        )
        .when(row.keyword.is_some() || !row.tags.is_empty(), |el| {
            el.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when_some(row.keyword.as_ref(), |el, keyword| {
                        el.child(ui::section("Keyword", palette))
                            .child(ui::badge(keyword.clone(), palette))
                    })
                    .when(!row.tags.is_empty(), |el| {
                        el.child(ui::section("Tags", palette)).child(
                            div().flex().min_w_0().gap_1().overflow_hidden().children(
                                row.tags.iter().map(|tag| ui::badge(tag.clone(), palette)),
                            ),
                        )
                    }),
            )
        })
}

fn actions(
    launcher: &Launcher,
    selected: usize,
    palette: Palette,
    cx: &mut Context<Launcher>,
) -> AnyElement {
    let items = launcher
        .snippet_menu_items()
        .into_iter()
        .map(|(action, label)| {
            let glyph = match action {
                SnippetMenuAction::Insert => Icon::Right,
                SnippetMenuAction::Copy | SnippetMenuAction::Duplicate => Icon::Copy,
                SnippetMenuAction::Edit => Icon::Edit,
                SnippetMenuAction::New => Icon::Plus,
                SnippetMenuAction::NewFromClipboard => Icon::Clipboard,
                SnippetMenuAction::Delete => Icon::Trash,
            };
            (label, glyph, action == SnippetMenuAction::Delete)
        });
    ui::actions(launcher, items, selected, palette, cx)
}

pub(crate) fn footer(launcher: &Launcher, palette: Palette, cx: &mut Context<Launcher>) -> Div {
    let Some(FeatureMode::Snippets(mode)) = launcher.local.mode.as_ref() else {
        return div();
    };
    let primary = if mode.selected_row().is_some() {
        Some("Insert Snippet")
    } else if mode.all_rows().is_empty() && launcher.collection_ready(true) {
        Some("New Snippet")
    } else {
        None
    };
    ui::footer(
        launcher,
        result_presentation::feature(ansa_domain::SearchRole::Snippets).glyph,
        "Snippets",
        primary,
        palette,
        cx,
    )
}
