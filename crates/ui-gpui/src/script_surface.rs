//! Scripts split surface: list, command detail, console and editor.
//!
//! The supervised runner stays in `ansa-scripts`; this module renders its
//! projected rows, run state and bounded console.

use crate::feature_mode::FeatureMode;
use crate::launcher_view::empty_state;
use crate::views::scripts::{ConsoleStream, ScriptRow};
use crate::visual::{Icon, Palette, icon, keys, tile};
use crate::*;
use gpui::{AnyElement, Div, SharedString, px};

pub(crate) fn body(
    launcher: &Launcher,
    palette: Palette,
    _window: &mut Window,
    cx: &mut Context<Launcher>,
) -> Div {
    let theme = palette.theme;
    let Some(FeatureMode::Scripts(mode)) = launcher.local.mode.as_ref() else {
        return div();
    };
    let rows: Vec<ScriptRow> = mode.visible_rows().cloned().collect();
    let selected = mode.selected_row().map(|row| row.id.clone());
    let editing = launcher.local.form.as_ref().filter(|form| form.is_script());
    let list = div()
        .id("script-list")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .py_1()
        .children(rows.iter().enumerate().map(|(index, row)| {
            let active = selected.as_deref() == Some(row.id.as_str()) && editing.is_none();
            let row_id = SharedString::from(format!("script-row:{}", row.id));
            let status = if row.running {
                "RUNNING"
            } else if row.keyword.is_some() {
                "IDLE"
            } else {
                ""
            };
            div()
                .id(row_id)
                .mx_2()
                .min_h(px(46.))
                .flex()
                .items_center()
                .gap_3()
                .px_3()
                .py_1()
                .rounded(px(8.))
                .when(active, |el| el.bg(theme.surface_raised))
                .hover(|el| el.bg(theme.surface))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.select_feature_row(index, cx);
                    crate::compat::focus(window, &this.input.focus_handle(cx), cx);
                    cx.notify();
                }))
                .child(tile(Icon::Open, 30., palette))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme.text)
                                .truncate()
                                .child(row.name.clone()),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_text)
                                .truncate()
                                .child(if row.description.trim().is_empty() {
                                    row.program.clone()
                                } else {
                                    row.description.clone()
                                }),
                        ),
                )
                .when(row.running, |el| {
                    el.child(
                        div()
                            .flex_none()
                            .rounded(px(5.))
                            .bg(theme.accent)
                            .px(px(6.))
                            .py(px(1.))
                            .text_xs()
                            .text_color(gpui::white())
                            .child("RUNNING"),
                    )
                })
                .when(!row.running && !status.is_empty(), |el| {
                    el.child(
                        div()
                            .flex_none()
                            .text_xs()
                            .text_color(palette.subtle)
                            .child(status),
                    )
                })
                .into_any_element()
        }));

    let right = if editing.is_some() {
        form_panel(launcher, palette, cx)
    } else {
        detail(launcher, palette, cx)
    };
    let empty = rows.is_empty().then(|| {
        empty_state(
            Icon::Open,
            "No scripts yet",
            "Press Ctrl+K → New Script to add a local command.",
            palette,
        )
    });
    let left = div()
        .w(px(320.))
        .flex_none()
        .h_full()
        .border_r_1()
        .border_color(theme.border)
        .flex()
        .flex_col()
        .when_some(empty, |el, node| el.child(node))
        .when(!rows.is_empty(), |el| el.child(list));

    div()
        .flex_1()
        .h_full()
        .min_h_0()
        .w_full()
        .flex()
        .child(left)
        .child(
            div()
                .relative()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .child(right)
                .when(launcher.local.script_menu.is_some(), |el| {
                    el.child(gpui::deferred(action_menu(launcher, palette, cx)).with_priority(11))
                }),
        )
}

fn detail(launcher: &Launcher, palette: Palette, cx: &mut Context<Launcher>) -> AnyElement {
    let theme = palette.theme;
    let Some(FeatureMode::Scripts(mode)) = launcher.local.mode.as_ref() else {
        return div().into_any_element();
    };
    let Some(row) = mode.selected_row() else {
        return empty_state(
            Icon::Open,
            "No script selected",
            "Choose a script on the left.",
            palette,
        )
        .into_any_element();
    };
    let run = mode.run_state();
    let running = run.running;
    let status = mode.status().to_owned();
    let name = row.name.clone();
    let keyword = row.keyword.clone();
    let description = row.description.clone();
    let command = if row.args.is_empty() {
        row.program.clone()
    } else {
        format!("{} {}", row.program, row.args.join(" "))
    };
    let cwd = row.cwd.clone();
    let lines: Vec<_> = mode
        .console()
        .iter()
        .rev()
        .take(200)
        .rev()
        .cloned()
        .collect();
    let console = if lines.is_empty() {
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .text_color(theme.muted_text)
            .child("Run the script to see output.")
            .into_any_element()
    } else {
        div()
            .id("script-console")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p_3()
            .flex()
            .flex_col()
            .gap(px(1.))
            .children(lines.into_iter().map(|line| {
                div()
                    .font_family(visual::MONO)
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(match line.stream {
                        ConsoleStream::Stderr | ConsoleStream::Error => theme.danger,
                        ConsoleStream::Info => theme.accent,
                        ConsoleStream::Stdout => theme.text,
                    })
                    .child(line.text)
            }))
            .into_any_element()
    };

    div()
        .id("script-detail")
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .p_5()
        .gap_3()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap_3()
                        .child(
                            div()
                                .text_size(px(24.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.text)
                                .truncate()
                                .child(name),
                        )
                        .when_some(keyword, |el, keyword| {
                            el.child(
                                div()
                                    .rounded(px(6.))
                                    .bg(theme.surface_raised)
                                    .border_1()
                                    .border_color(theme.border)
                                    .px_2()
                                    .py(px(2.))
                                    .text_xs()
                                    .text_color(theme.accent)
                                    .child(format!("{{{keyword}}}")),
                            )
                        }),
                )
                .child(
                    div()
                        .id("script-run")
                        .flex_none()
                        .rounded(px(7.))
                        .bg(if running { theme.danger } else { theme.accent })
                        .text_color(gpui::white())
                        .px_3()
                        .py_1()
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.feature_activate(window, cx);
                        }))
                        .child(if running { "Cancel" } else { "Run" }),
                ),
        )
        .child(
            div()
                .rounded(px(8.))
                .bg(theme.surface)
                .border_1()
                .border_color(theme.border)
                .px_3()
                .py_2()
                .font_family(visual::MONO)
                .text_size(px(13.))
                .text_color(theme.text)
                .child(command),
        )
        .when(!description.trim().is_empty(), |el| {
            el.child(
                div()
                    .text_sm()
                    .line_height(px(20.))
                    .text_color(theme.muted_text)
                    .child(description),
            )
        })
        .when_some(cwd, |el, cwd| {
            el.child(
                div()
                    .text_xs()
                    .font_family(visual::MONO)
                    .text_color(theme.muted_text)
                    .child(format!("cwd: {cwd}")),
            )
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .text_xs()
                .text_color(theme.muted_text)
                .child(status)
                .when(run.killed, |el| el.child("cancelled"))
                .when(run.truncated > 0, |el| {
                    el.child(format!("{} lines dropped", run.truncated))
                }),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .rounded(px(10.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .overflow_hidden()
                .child(console),
        )
        .child(footer_hint(palette))
        .into_any_element()
}

fn form_panel(launcher: &Launcher, palette: Palette, cx: &mut Context<Launcher>) -> AnyElement {
    let theme = palette.theme;
    let Some(form) = launcher.local.form.as_ref() else {
        return div().into_any_element();
    };
    let labels = form.field_labels();
    let fields = (0..form.field_count()).map(|index| {
        let active = form.focus == index;
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .text_xs()
                    .text_color(if active {
                        theme.accent
                    } else {
                        theme.muted_text
                    })
                    .child(labels[index]),
            )
            .child(
                div()
                    .h(px(28.))
                    .rounded(px(7.))
                    .border_1()
                    .border_color(if active { theme.accent } else { theme.border })
                    .bg(theme.surface)
                    .px_2()
                    .child(launcher.form_inputs[index].clone()),
            )
            .into_any_element()
    });

    div()
        .id("script-form")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p_3()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .text_size(px(22.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.text)
                .child(form.title()),
        )
        .children(fields)
        .when_some(form.error.clone(), |el, error| {
            el.child(div().text_xs().text_color(theme.danger).child(error))
        })
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .id("script-save")
                        .px_3()
                        .py_1()
                        .rounded(px(6.))
                        .bg(theme.accent)
                        .text_color(gpui::white())
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.save_form(window, cx);
                        }))
                        .child("Save"),
                )
                .child(
                    div()
                        .id("script-cancel")
                        .px_3()
                        .py_1()
                        .rounded(px(6.))
                        .border_1()
                        .border_color(theme.border)
                        .cursor_pointer()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.close_feature_overlays(window, cx);
                            cx.notify();
                        }))
                        .child("Cancel"),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_text)
                        .child("Tab next · Enter save · Esc cancel"),
                ),
        )
        .into_any_element()
}

fn footer_hint(palette: Palette) -> AnyElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        .text_xs()
        .text_color(palette.theme.muted_text)
        .child(keys(&["↵"], palette))
        .child("Run / Cancel")
        .child(keys(&["Ctrl", "K"], palette))
        .child("Actions")
        .into_any_element()
}

fn action_menu(launcher: &Launcher, palette: Palette, cx: &mut Context<Launcher>) -> AnyElement {
    let theme = palette.theme;
    let items = launcher.script_menu_items();
    let selected = launcher.local.script_menu.unwrap_or(0);
    div()
        .id("script-actions")
        .absolute()
        .top(px(8.))
        .right(px(8.))
        .w(px(220.))
        .rounded(px(9.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.surface_raised)
        .p_1()
        .occlude()
        .child(
            div()
                .px_2()
                .py_1()
                .text_xs()
                .text_color(theme.muted_text)
                .child("Actions"),
        )
        .children(
            items
                .into_iter()
                .enumerate()
                .map(|(index, (_action, label))| {
                    let active = index == selected;
                    div()
                        .id(SharedString::from(format!("script-action:{index}")))
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_2()
                        .py_2()
                        .rounded(px(6.))
                        .when(active, |el| el.bg(theme.surface))
                        .hover(|el| el.bg(theme.surface))
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.local.script_menu = Some(index);
                            this.execute_feature_menu(window, cx);
                        }))
                        .child(div().text_sm().child(label))
                        .when(active, |el| {
                            el.child(icon(Icon::Right, 12., palette.subtle))
                        })
                        .into_any_element()
                }),
        )
        .into_any_element()
}

/// Compact footer for the scripts mode.
pub(crate) fn footer(launcher: &Launcher, palette: Palette, cx: &mut Context<Launcher>) -> Div {
    let theme = palette.theme;
    let editing = launcher
        .local
        .form
        .as_ref()
        .is_some_and(|form| form.is_script());
    let running = matches!(
        launcher.local.mode.as_ref(),
        Some(FeatureMode::Scripts(mode)) if mode.is_running()
    );
    let (primary, shortcut) = if editing {
        ("Save", "Enter")
    } else if running {
        ("Cancel", "↵")
    } else {
        ("Run", "↵")
    };
    let status = match launcher.local.mode.as_ref() {
        Some(FeatureMode::Scripts(mode)) => mode.status().to_owned(),
        _ => String::new(),
    };
    div()
        .h(px(42.))
        .flex_none()
        .px_3()
        .bg(if launcher.glass {
            palette.footer.opacity(0.70)
        } else {
            palette.footer
        })
        .border_t_1()
        .border_color(theme.border)
        .flex()
        .items_center()
        .justify_between()
        .child(
            div()
                .flex()
                .items_center()
                .gap_3()
                .min_w_0()
                .child(div().text_xs().text_color(theme.text).child("Scripts"))
                .when(!status.is_empty(), |el| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_text)
                            .truncate()
                            .child(status),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id("script-footer-primary")
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .h(px(28.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|el| el.bg(palette.hover))
                        .on_click(cx.listener(|this, _, window, cx| {
                            if this.form_open() {
                                this.save_form(window, cx);
                            } else {
                                this.feature_activate(window, cx);
                            }
                        }))
                        .child(div().text_xs().text_color(theme.text).child(primary))
                        .child(keys(&[shortcut], palette)),
                )
                .child(
                    div()
                        .id("script-footer-actions")
                        .flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .h(px(28.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|el| el.bg(palette.hover))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.toggle_feature_menu();
                            cx.notify();
                        }))
                        .child(div().text_xs().text_color(theme.text).child("Actions"))
                        .child(keys(&["Ctrl", "K"], palette)),
                ),
        )
}
