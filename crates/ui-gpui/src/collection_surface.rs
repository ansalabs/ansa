//! Shared launcher chrome for the Snippets and Scripts collections.

use crate::visual::{Icon, Palette, icon, keys, tile};
use crate::*;
use gpui::{Animation, AnimationExt, AnyElement, Div, ScrollHandle, SharedString, Stateful, px};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum HoverTarget {
    Button(&'static str),
    Row(usize),
}

fn hover_surface(
    control: Stateful<Div>,
    target: HoverTarget,
    launcher: &Launcher,
    palette: Palette,
    cx: &mut Context<Launcher>,
) -> Stateful<Div> {
    control
        .relative()
        .on_hover(cx.listener(move |this, over: &bool, _, cx| {
            if *over {
                this.collection_hover = Some(target);
            } else if this.collection_hover == Some(target) {
                this.collection_hover = None;
            }
            cx.notify();
        }))
        .when(launcher.collection_hover == Some(target), |el| {
            el.child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(px(6.))
                    .bg(palette.hover)
                    .with_animation(
                        "collection-hover",
                        Animation::new(std::time::Duration::from_millis(120)),
                        |el, progress| el.opacity(0.8 * progress),
                    ),
            )
        })
}

pub(crate) fn split(list: impl IntoElement, detail: impl IntoElement) -> Div {
    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .child(list)
        .child(div().flex_1().min_w_0().min_h_0().flex().child(detail))
}

pub(crate) fn section(label: &'static str, palette: Palette) -> Div {
    div()
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(palette.subtle)
        .child(label)
}

pub(crate) fn list(
    label: &'static str,
    count: usize,
    scroll: &ScrollHandle,
    palette: Palette,
    rows: impl IntoIterator<Item = Stateful<Div>>,
) -> Stateful<Div> {
    div()
        .id(label)
        .w(gpui::relative(0.42))
        .flex_none()
        .min_h_0()
        .flex()
        .flex_col()
        .border_r_1()
        .border_color(palette.line)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .px_4()
                .pt_3()
                .pb_2()
                .child(section(label, palette))
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.subtle)
                        .child(count.to_string()),
                ),
        )
        .child(
            div()
                .id("collection-rows")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .px_2()
                .pb_2()
                .children(rows),
        )
}

pub(crate) fn row(
    index: usize,
    selected: bool,
    glyph: Icon,
    text: (&str, &str),
    palette: Palette,
    launcher: &Launcher,
    cx: &mut Context<Launcher>,
) -> Stateful<Div> {
    let (name, subtitle) = text;
    let control = div()
        .id(("collection-item", index))
        .h(px(44.))
        .flex_none()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .rounded(px(7.))
        .cursor_pointer()
        .when(selected, |el| el.bg(palette.theme.surface_raised))
        .active(|el| el.bg(palette.field));
    hover_surface(control, HoverTarget::Row(index), launcher, palette, cx)
        .child(tile(glyph, 28., palette).relative())
        .child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(div().text_sm().truncate().child(name.to_owned()))
                .when(!subtitle.is_empty(), |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(palette.subtle)
                            .truncate()
                            .child(subtitle.to_owned()),
                    )
                }),
        )
}

pub(crate) fn badge(label: impl Into<SharedString>, palette: Palette) -> Div {
    div()
        .max_w(px(120.))
        .rounded(px(5.))
        .bg(palette.key)
        .px_2()
        .py(px(2.))
        .text_xs()
        .text_color(palette.subtle)
        .truncate()
        .child(label.into())
}

pub(crate) fn heading(glyph: Icon, name: &str, palette: Palette) -> Div {
    div()
        .flex()
        .items_center()
        .gap_3()
        .child(tile(glyph, 36., palette))
        .child(
            div()
                .min_w_0()
                .text_lg()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .truncate()
                .child(name.to_owned()),
        )
}

pub(crate) fn empty(
    glyph: Icon,
    title: &'static str,
    description: &'static str,
    palette: Palette,
) -> Div {
    div()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_3()
        .pb_6()
        .px_5()
        .text_center()
        .child(tile(glyph, 44., palette))
        .child(
            div()
                .text_size(px(16.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            div()
                .max_w(px(330.))
                .text_size(px(13.))
                .line_height(px(19.))
                .text_color(palette.subtle)
                .child(description),
        )
}

pub(crate) fn button(
    id: &'static str,
    label: &str,
    shortcut: &[&str],
    palette: Palette,
    launcher: &Launcher,
    cx: &mut Context<Launcher>,
) -> Stateful<Div> {
    let control = div()
        .id(id)
        .h(px(28.))
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .rounded(px(6.))
        .cursor_pointer()
        .active(|el| el.bg(palette.key))
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM);
    hover_surface(control, HoverTarget::Button(id), launcher, palette, cx)
        .child(div().relative().child(label.to_owned()))
        .when(!shortcut.is_empty(), |el| {
            el.child(keys(shortcut, palette).relative())
        })
}

pub(crate) fn create_button(
    launcher: &Launcher,
    snippet: bool,
    palette: Palette,
    cx: &mut Context<Launcher>,
) -> Stateful<Div> {
    button(
        "create-collection-entry",
        if snippet {
            "Create Snippet"
        } else {
            "Create Script"
        },
        &[],
        palette,
        launcher,
        cx,
    )
    .h(px(32.))
    .px_3()
    .border_1()
    .border_color(palette.line)
    .bg(palette.field)
    .on_click(cx.listener(move |this, _, window, cx| {
        if snippet {
            this.open_snippet_form(None, false, window, cx);
        } else {
            this.open_script_form(None, false, window, cx);
        }
    }))
}

pub(crate) fn library_state(launcher: &Launcher, snippet: bool, palette: Palette) -> Option<Div> {
    if launcher.smoke_fixture {
        return None;
    }
    if launcher.storage_error.is_some() {
        return Some(empty(
            Icon::Warning,
            "Local storage unavailable",
            "Check Settings for details about local storage.",
            palette,
        ));
    }
    if launcher.driver.is_none() {
        return Some(empty(
            Icon::Refresh,
            "Opening library…",
            "Loading your local collection.",
            palette,
        ));
    }
    (!launcher.collection_ready(snippet)).then(|| {
        empty(
            Icon::Warning,
            "Library unavailable",
            "Ansa couldn’t open this collection.",
            palette,
        )
    })
}

pub(crate) fn footer(
    launcher: &Launcher,
    glyph: Icon,
    title: &'static str,
    primary: Option<&'static str>,
    palette: Palette,
    cx: &mut Context<Launcher>,
) -> Div {
    let editing = launcher.form_open();
    let menu_open = launcher.feature_menu_open();
    let screen = launcher
        .local
        .form
        .as_ref()
        .map_or(title, |form| form.title());
    let save = launcher.local.form.as_ref().map(|form| {
        if form.is_snippet() {
            "Save Snippet"
        } else {
            "Save Script"
        }
    });
    div()
        .h(px(42.))
        .flex_none()
        .px_3()
        .bg(palette.footer)
        .border_t_1()
        .border_color(palette.line)
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .flex()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(icon(glyph, 15., palette.subtle))
                .child(div().text_xs().truncate().child(screen)),
        )
        .child(
            div()
                .flex_none()
                .flex()
                .items_center()
                .gap_1()
                .when(editing, |el| {
                    el.child(
                        button(
                            "collection-cancel",
                            "Cancel",
                            &["Esc"],
                            palette,
                            launcher,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.cancel_collection_editor(window, cx);
                            cx.notify();
                        })),
                    )
                })
                .when_some(save.or(primary), |el, label| {
                    el.child(
                        button(
                            "collection-primary",
                            label,
                            if editing { &["Ctrl", "↵"] } else { &["↵"] },
                            palette,
                            launcher,
                            cx,
                        )
                        .when(editing, |el| el.bg(palette.theme.surface_raised))
                        .on_click(cx.listener(
                            move |this, _, window, cx| {
                                if label == "New Snippet" {
                                    this.open_snippet_form(None, false, window, cx);
                                } else if label == "New Script" {
                                    this.open_script_form(None, false, window, cx);
                                } else if !this.feature_menu_open() {
                                    this.execute_primary(window, cx);
                                }
                            },
                        )),
                    )
                })
                .when(!editing, |el| {
                    el.when(primary.is_some(), |el| {
                        el.child(div().h(px(16.)).w(px(1.)).bg(palette.line))
                    })
                    .child(
                        button(
                            "collection-actions",
                            "Actions",
                            &["Ctrl", "K"],
                            palette,
                            launcher,
                            cx,
                        )
                        .when(menu_open, |el| el.bg(palette.theme.surface_raised))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_feature_menu(window, cx);
                            cx.notify();
                        })),
                    )
                }),
        )
}

pub(crate) fn actions(
    launcher: &Launcher,
    items: impl IntoIterator<Item = (&'static str, Icon, bool)>,
    selected: usize,
    palette: Palette,
    cx: &mut Context<Launcher>,
) -> AnyElement {
    let rows: Vec<_> = items.into_iter().collect();
    gpui::deferred(
        div()
            .id("collection-action-popover")
            .absolute()
            .right(px(12.))
            .bottom(px(8.))
            .w(px(254.))
            .rounded(px(10.))
            .border_1()
            .border_color(palette.line)
            .bg(palette.theme.surface)
            .shadow_lg()
            .occlude()
            .p_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .h(px(32.))
                    .border_b_1()
                    .border_color(palette.line)
                    .child(icon(Icon::Search, 14., palette.subtle))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(launcher.action_input.clone()),
                    ),
            )
            .when(rows.is_empty(), |el| {
                el.child(
                    div()
                        .px_2()
                        .py_3()
                        .text_sm()
                        .text_color(palette.subtle)
                        .child("No matching actions"),
                )
            })
            .children(
                rows.into_iter()
                    .enumerate()
                    .map(|(index, (label, glyph, danger))| {
                        let color = if danger {
                            palette.theme.danger
                        } else {
                            palette.theme.text
                        };
                        div()
                            .id(("collection-action", index))
                            .h(px(31.))
                            .flex()
                            .items_center()
                            .gap_2()
                            .px_2()
                            .rounded(px(6.))
                            .when(index == selected, |el| el.bg(palette.theme.surface_raised))
                            .hover(|el| el.bg(palette.hover))
                            .cursor_pointer()
                            .text_sm()
                            .text_color(color)
                            .child(icon(
                                glyph,
                                15.,
                                if danger { color } else { palette.subtle },
                            ))
                            .child(div().flex_1().child(label))
                            .when(index == selected, |el| el.child(keys(&["↵"], palette)))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this.local.snippet_menu.is_some() {
                                    this.local.snippet_menu = Some(index);
                                } else if this.local.script_menu.is_some() {
                                    this.local.script_menu = Some(index);
                                }
                                this.execute_feature_menu(window, cx);
                                cx.notify();
                            }))
                    }),
            ),
    )
    .with_priority(11)
    .into_any_element()
}

pub(crate) fn dismiss_actions_layer(cx: &mut Context<Launcher>) -> Stateful<Div> {
    div()
        .id("dismiss-collection-actions")
        .absolute()
        .inset_0()
        .on_click(cx.listener(|this, _, window, cx| {
            this.toggle_feature_menu(window, cx);
            cx.notify();
        }))
}
