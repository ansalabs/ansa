//! Script command collection and output.

use crate::collection_surface as ui;
use crate::feature_mode::{FeatureMode, ScriptMenuAction, quote_arguments};
use crate::views::scripts::{ConsoleStream, ScriptRow, ScriptsMode};
use crate::visual::{Icon, Palette};
use crate::*;
use gpui::{AnyElement, Div, SharedString, px};

pub(crate) fn body(launcher: &Launcher, palette: Palette, cx: &mut Context<Launcher>) -> Div {
    let Some(FeatureMode::Scripts(mode)) = launcher.local.mode.as_ref() else {
        return div();
    };
    let body = if let Some(selected) = mode.selected_row() {
        let rows = mode.visible_rows().enumerate().map(|(index, row)| {
            let subtitle = row
                .description
                .lines()
                .next()
                .filter(|line| !line.is_empty())
                .unwrap_or(&row.program);
            ui::row(
                index,
                selected.id == row.id,
                result_presentation::feature(ansa_domain::SearchRole::Script).glyph,
                (&row.name, subtitle),
                palette,
                launcher,
                cx,
            )
            .when(row.running, |el| el.child(ui::badge("Running", palette)))
            .on_click(cx.listener(
                move |this, event: &gpui::ClickEvent, window, cx| {
                    this.select_feature_row(index, cx);
                    this.focus_feature_search(window, cx);
                    if event.click_count() == 2 {
                        this.execute_primary(window, cx);
                    }
                    cx.notify();
                },
            ))
        });
        ui::split(
            ui::list(
                "Script Commands",
                mode.visible_indices().len(),
                &launcher.collection_scroll,
                palette,
                rows,
            ),
            detail(selected, mode, &launcher.script_output_scroll, palette),
        )
    } else if let Some(state) = ui::library_state(launcher, false, palette) {
        state
    } else if mode.rows().is_empty() {
        ui::empty(
            result_presentation::feature(ansa_domain::SearchRole::Scripts).glyph,
            "No script commands yet",
            "Run your local scripts and commands directly from ANSA.",
            palette,
        )
        .child(ui::create_button(launcher, false, palette, cx))
    } else {
        ui::empty(
            Icon::Search,
            "No matching scripts",
            "Try a different name, keyword, or program.",
            palette,
        )
    };
    body.relative()
        .when_some(launcher.local.script_menu, |el, selected| {
            el.child(ui::dismiss_actions_layer(cx))
                .child(actions(launcher, selected, palette, cx))
        })
}

fn detail(
    row: &ScriptRow,
    mode: &ScriptsMode,
    scroll: &gpui::ScrollHandle,
    palette: Palette,
) -> Div {
    let run = mode.run_state();
    let owns_output = run.script_id.as_deref() == Some(&row.id);
    let status = if !owns_output {
        if mode.is_running() {
            "Another script is running".into()
        } else {
            "Ready to run".into()
        }
    } else if run.running {
        "Running".into()
    } else if run.killed {
        "Cancelled".into()
    } else if let Some(code) = run.last_exit {
        format!("Exit code {code}")
    } else if run.error.is_some() {
        "Runner error".into()
    } else {
        "Finished".into()
    };
    let command = std::iter::once(row.program.clone())
        .chain(row.args.iter().cloned())
        .collect::<Vec<_>>();
    let lines = mode.console().iter().filter(|_| owns_output);
    div()
        .flex_1()
        .min_w_0()
        .min_h_0()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .child(ui::heading(
            result_presentation::feature(ansa_domain::SearchRole::Script).glyph,
            &row.name,
            palette,
        ))
        .child(
            div()
                .id("script-command-details")
                .max_h(px(132.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .gap_2()
                .when(!row.description.trim().is_empty(), |el| {
                    el.child(
                        div()
                            .text_sm()
                            .text_color(palette.subtle)
                            .child(row.description.clone()),
                    )
                })
                .child(ui::section("Command", palette))
                .child(
                    div()
                        .rounded(px(6.))
                        .bg(palette.theme.surface)
                        .px_2()
                        .py_1()
                        .font_family(visual::MONO)
                        .text_xs()
                        .child(quote_arguments(&command)),
                )
                .when_some(row.cwd.as_ref(), |el, cwd| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(palette.subtle)
                            .child(format!("Working directory: {cwd}")),
                    )
                })
                .when_some(row.keyword.as_ref(), |el, keyword| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(palette.subtle)
                            .child(format!("Keyword: {keyword}")),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_2()
                .child(ui::section("Output", palette))
                .child(ui::badge(status, palette)),
        )
        .child(
            div()
                .id(SharedString::from(format!("script-output:{}", row.id)))
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .rounded(px(8.))
                .when(owns_output, |el| el.track_scroll(scroll))
                .border_1()
                .border_color(palette.line)
                .bg(palette.theme.surface)
                .p_3()
                .when(!owns_output || mode.console().is_empty(), |el| {
                    el.child(
                        div()
                            .text_sm()
                            .text_color(palette.subtle)
                            .child("No output to display."),
                    )
                })
                .children(lines.map(|line| {
                    let color = match line.stream {
                        ConsoleStream::Stderr | ConsoleStream::Error => palette.theme.danger,
                        ConsoleStream::Info => palette.subtle,
                        ConsoleStream::Stdout => palette.theme.text,
                    };
                    div()
                        .font_family(visual::MONO)
                        .text_xs()
                        .line_height(px(18.))
                        .text_color(color)
                        .child(line.text.clone())
                })),
        )
}

fn actions(
    launcher: &Launcher,
    selected: usize,
    palette: Palette,
    cx: &mut Context<Launcher>,
) -> AnyElement {
    let items = launcher
        .script_menu_items()
        .into_iter()
        .map(|(action, label)| {
            let glyph = match action {
                ScriptMenuAction::Run => Icon::Play,
                ScriptMenuAction::Cancel => Icon::Stop,
                ScriptMenuAction::Edit => Icon::Edit,
                ScriptMenuAction::Duplicate => Icon::Copy,
                ScriptMenuAction::New => Icon::Plus,
                ScriptMenuAction::ClearConsole => Icon::Refresh,
                ScriptMenuAction::Delete => Icon::Trash,
            };
            (label, glyph, action == ScriptMenuAction::Delete)
        });
    ui::actions(launcher, items, selected, palette, cx)
}

pub(crate) fn footer(launcher: &Launcher, palette: Palette, cx: &mut Context<Launcher>) -> Div {
    let Some(FeatureMode::Scripts(mode)) = launcher.local.mode.as_ref() else {
        return div();
    };
    let primary = if mode.selected_row().is_some_and(|row| row.running) {
        Some("Cancel Run")
    } else if mode.is_running() {
        None
    } else if mode.selected_row().is_some() {
        Some("Run Script")
    } else if mode.rows().is_empty() && launcher.collection_ready(false) {
        Some("New Script")
    } else {
        None
    };
    ui::footer(
        launcher,
        result_presentation::feature(ansa_domain::SearchRole::Scripts).glyph,
        "Script Commands",
        primary,
        palette,
        cx,
    )
}
