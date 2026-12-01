//! Purpose-built editors using the launcher's shared fields and action controls.

use crate::collection_surface::button;
use crate::feature_mode::{FeatureForm, quote_arguments, split_arguments};
use crate::visual::{Icon, Palette, icon};
use crate::*;
use gpui::{Animation, AnimationExt, AnyElement, Div, Stateful, px};

pub(crate) const TWO_COLUMNS_WIDTH: f32 = 650.;

pub(crate) fn render(
    launcher: &Launcher,
    window: &Window,
    palette: Palette,
    cx: &mut Context<Launcher>,
) -> AnyElement {
    let Some(form) = launcher.local.form.as_ref() else {
        return div().into_any_element();
    };
    let editor = Editor {
        launcher,
        form,
        window,
        palette,
    };
    let wide = window.viewport_size().width >= px(TWO_COLUMNS_WIDTH);
    let snippet = form.is_snippet();
    let content = if wide {
        let left = if snippet {
            editor.field(3, true, cx).into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .gap_3()
                .children([2, 3, 4].map(|index| editor.field(index, false, cx)))
                .into_any_element()
        };
        let metadata: &[usize] = if snippet { &[0, 1, 2] } else { &[0, 1, 5] };
        div()
            .id("editor-columns")
            .flex_1()
            .min_h_0()
            .flex()
            .gap_6()
            .px_7()
            .py_5()
            .child(
                div()
                    .id("editor-content")
                    .w(gpui::relative(0.52))
                    .flex_none()
                    .min_w_0()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .when(!snippet, |el| el.overflow_y_scroll())
                    .child(left),
            )
            .child(
                div()
                    .id("editor-metadata")
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .children(metadata.iter().map(|&index| editor.field(index, false, cx))),
            )
            .into_any_element()
    } else {
        div()
            .id("editor-stacked")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&launcher.editor_scroll)
            .flex()
            .flex_col()
            .gap_4()
            .p_5()
            .children(
                form.tab_order()
                    .iter()
                    .map(|&index| editor.field(index, false, cx)),
            )
            .into_any_element()
    };

    div()
        .id("collection-editor-screen")
        .key_context("CollectionEditor")
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .relative()
        .child(content)
        .when_some(
            form.error.as_ref().filter(|_| form.error_field.is_none()),
            |el, error| {
                el.child(
                    div()
                        .absolute()
                        .bottom(px(8.))
                        .left(px(28.))
                        .right(px(28.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(palette.line)
                        .bg(palette.footer)
                        .px_3()
                        .py_2()
                        .text_xs()
                        .text_color(palette.theme.danger)
                        .child(error.clone()),
                )
            },
        )
        .when_some(form.placeholder, |el, selected| {
            el.child(
                div()
                    .id("dismiss-placeholder-picker")
                    .absolute()
                    .inset_0()
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.toggle_placeholder_picker(window, cx)
                    })),
            )
            .child(picker(launcher, selected, palette, cx))
        })
        .into_any_element()
}

struct Editor<'a> {
    launcher: &'a Launcher,
    form: &'a FeatureForm,
    window: &'a Window,
    palette: Palette,
}

impl Editor<'_> {
    fn field(&self, index: usize, fill: bool, cx: &mut Context<Launcher>) -> Stateful<Div> {
        let palette = self.palette;
        let snippet = self.form.is_snippet();
        let body = snippet && index == 3;
        let tags = snippet && index == 2;
        let path = !snippet && matches!(index, 2 | 4);
        let monospace = !snippet && matches!(index, 2..=4);
        let optional = if snippet {
            matches!(index, 1 | 2)
        } else {
            matches!(index, 1 | 3 | 4 | 5)
        };
        let error = self
            .form
            .error
            .as_ref()
            .filter(|_| self.form.error_field == Some(index));
        let input = &self.launcher.form_inputs[index];
        let focused = input.focus_handle(cx).is_focused(self.window)
            || (body && self.form.placeholder.is_some());
        let field_border = if error.is_some() {
            palette.theme.danger
        } else if focused {
            palette.focus_border
        } else {
            palette.line
        };
        let field_height = if body {
            208.
        } else {
            (20. * self.form.visible_lines(index) as f32 + 16.).max(36.)
        };
        let surface = div()
            .id(("editor-input", index))
            .when(path, |el| el.key_context("ScriptPath"))
            .when(tags, |el| el.key_context("SnippetTags"))
            .when_else(
                fill,
                |el| el.flex_1().min_h(px(136.)),
                |el| el.h(px(field_height)).flex_none(),
            )
            .flex()
            .items_center()
            .gap_2()
            .rounded(px(7.))
            .border_1()
            .border_color(field_border)
            .bg(palette.field)
            .when(!focused && error.is_none(), |el| {
                el.hover(|style| style.border_color(palette.focus_border.opacity(0.7)))
            })
            .px_3()
            .when(body, |el| el.py_3())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(body, |el| el.h_full())
                    .when(monospace, |el| el.font_family(visual::MONO))
                    .child(input.clone()),
            )
            .when(path, |el| {
                let busy = self.form.choosing_path;
                el.child(div().h(px(16.)).w(px(1.)).bg(palette.line)).child(
                    button(
                        if index == 2 {
                            "pick-program"
                        } else {
                            "pick-directory"
                        },
                        "Browse…",
                        &[],
                        palette,
                        self.launcher,
                        cx,
                    )
                    .h(px(24.))
                    .when_else(
                        busy,
                        |el| el.opacity(0.45).cursor_default(),
                        |el| {
                            el.on_click(cx.listener(move |this, _, window, cx| {
                                this.pick_script_path(index, window, cx)
                            }))
                        },
                    ),
                )
            });
        let surface = if focused && error.is_none() {
            surface
                .with_animation(
                    ("editor-focus", index),
                    Animation::new(std::time::Duration::from_millis(120)),
                    move |el, progress| {
                        el.border_color(
                            palette
                                .line
                                .blend(palette.focus_border.opacity(0.75 + 0.25 * progress)),
                        )
                    },
                )
                .into_any_element()
        } else {
            surface.into_any_element()
        };
        let helper = match (snippet, index) {
            (true, 0) => "Use a name you’ll recognize in search.",
            (true, 1) | (false, 1) => "A short alias for finding this entry in ANSA.",
            (true, 2) => "Enter adds a tag. Ctrl+Backspace removes the last.",
            (true, 3) => "Placeholders fill in values such as the date or clipboard text.",
            (false, 2) => "Executable name or path. Ctrl+O opens the picker.",
            (false, 3) => "Quote values containing spaces. Arguments are passed directly.",
            (false, 4) => "Leave blank to inherit. Ctrl+O opens the picker.",
            (_, _) => "",
        };
        div()
            .id(("editor-field", index))
            .flex()
            .flex_col()
            .min_w_0()
            .gap_1()
            .when_else(fill, |el| el.flex_1().min_h_0(), |el| el.flex_none())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .line_height(px(16.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(self.form.field_labels()[index]),
                    )
                    .when(optional, |el| {
                        el.child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.theme.muted_text)
                                .child("Optional"),
                        )
                    }),
            )
            .child(surface)
            .when(tags && !self.form.tags.is_empty(), |el| {
                el.child(self.tag_chips(cx))
            })
            .when(body, |el| {
                el.child(
                    div().flex().pt_1().child(
                        button(
                            "choose-placeholder",
                            "Insert Placeholder",
                            &["Ctrl", "K"],
                            palette,
                            self.launcher,
                            cx,
                        )
                        .border_1()
                        .border_color(palette.line)
                        .bg(palette.footer)
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.toggle_placeholder_picker(window, cx)
                        })),
                    ),
                )
            })
            .child(
                div()
                    .min_h(px(16.))
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .text_color(if error.is_some() {
                        palette.theme.danger
                    } else {
                        palette.theme.muted_text
                    })
                    .child(error.cloned().unwrap_or_else(|| helper.to_owned())),
            )
            .when(!snippet && index == 4, |el| {
                el.child(command_preview(self.form, palette))
            })
    }

    fn tag_chips(&self, cx: &mut Context<Launcher>) -> Stateful<Div> {
        let palette = self.palette;
        div()
            .id("snippet-tag-chips")
            .max_h(px(100.))
            .overflow_y_scroll()
            .flex()
            .flex_wrap()
            .gap_1()
            .children(self.form.tags.iter().enumerate().map(|(index, tag)| {
                div()
                    .id(("remove-snippet-tag", index))
                    .h(px(24.))
                    .max_w_full()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .rounded(px(5.))
                    .border_1()
                    .border_color(palette.line)
                    .bg(palette.footer)
                    .hover(|el| el.bg(palette.hover))
                    .cursor_pointer()
                    .child(div().min_w_0().truncate().text_xs().child(tag.clone()))
                    .child(div().flex_none().text_color(palette.subtle).child("×"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.remove_editor_tag(Some(index), window, cx)
                    }))
            }))
    }
}

fn command_preview(form: &FeatureForm, palette: Palette) -> Div {
    let program = form.values[2].trim();
    let preview = if program.is_empty() {
        "Choose a program to preview the command.".to_owned()
    } else if let Ok(args) = split_arguments(&form.values[3]) {
        let argv: Vec<_> = std::iter::once(program.to_owned()).chain(args).collect();
        let preview = quote_arguments(&argv);
        let mut bounded: String = preview.chars().take(480).collect();
        if bounded.len() < preview.len() {
            bounded.push('…');
        }
        bounded
    } else {
        "Finish the quoted argument to preview the command.".to_owned()
    };
    div()
        .flex()
        .flex_col()
        .gap_2()
        .pt_1()
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(crate::collection_surface::section(
                    "Command Preview",
                    palette,
                ))
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.theme.muted_text)
                        .child("Direct execution"),
                ),
        )
        .child(
            div()
                .id("command-preview")
                .min_h(px(36.))
                .max_h(px(76.))
                .overflow_y_scroll()
                .rounded(px(7.))
                .border_1()
                .border_color(palette.line)
                .bg(palette.footer)
                .px_3()
                .py_2()
                .font_family(visual::MONO)
                .text_size(px(12.))
                .line_height(px(19.))
                .text_color(if program.is_empty() {
                    palette.theme.muted_text
                } else {
                    palette.theme.text
                })
                .child(preview),
        )
}

fn picker(
    launcher: &Launcher,
    selected: usize,
    palette: Palette,
    cx: &mut Context<Launcher>,
) -> AnyElement {
    let descriptions = [
        "Current date",
        "Current time",
        "Current date and time",
        "Clipboard text",
        "Unique identifier",
    ];
    gpui::deferred(
        div()
            .id("placeholder-picker")
            .track_focus(&launcher.actions_focus)
            .absolute()
            .left(px(28.))
            .bottom(px(54.))
            .w(px(276.))
            .occlude()
            .border_1()
            .border_color(palette.line)
            .rounded(px(8.))
            .bg(palette.footer)
            .p_1()
            .child(
                div()
                    .px_2()
                    .py_1()
                    .child(crate::collection_surface::section(
                        "Insert Placeholder",
                        palette,
                    )),
            )
            .children(
                ansa_snippets::PLACEHOLDER_NAMES
                    .iter()
                    .zip(descriptions)
                    .enumerate()
                    .map(|(index, (name, description))| {
                        div()
                            .id(("placeholder-option", index))
                            .h(px(32.))
                            .rounded(px(5.))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_2()
                            .cursor_pointer()
                            .when(index == selected, |el| el.bg(palette.field))
                            .hover(|el| el.bg(palette.hover))
                            .child(
                                div()
                                    .font_family(visual::MONO)
                                    .text_xs()
                                    .child(format!("{{{name}}}")),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(palette.subtle)
                                    .child(description),
                            )
                            .when(index == selected, |el| {
                                el.child(icon(Icon::Right, 12., palette.subtle))
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.insert_placeholder(index, window, cx)
                            }))
                    }),
            )
            .with_animation(
                "placeholder-reveal",
                Animation::new(std::time::Duration::from_millis(120)),
                |el, progress| el.opacity(0.8 + 0.2 * progress),
            ),
    )
    .with_priority(11)
    .into_any_element()
}
