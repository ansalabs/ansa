//! Clipboard History surface rendering.
//!
//! Layout and interaction live here; capture, sealing, search and insertion stay
//! in `ansa-clipboard` and `feature_mode`. The surface reads only the bounded
//! projection already loaded by the shell, never the store on the render path.

use crate::feature_mode::{FeatureMode, MAX_CLIPBOARD_PREVIEW_CHARS};
use crate::launcher_view::empty_state;
use crate::views::clipboard::{
    ClipboardKind, ClipboardPreview, ClipboardRow, ClipboardTypeFilter, LinkPreviewStatus,
    day_label,
};
use crate::visual::tile;
use crate::*;
use gpui::{
    AnyElement, Div, Image as GpuiImage, ImageFormat as GpuiImageFormat, ObjectFit, deferred, img,
};

fn type_icon(kind: ClipboardKind) -> Icon {
    match kind {
        ClipboardKind::Text => Icon::Doc,
        ClipboardKind::Link => Icon::Link,
        ClipboardKind::Image => Icon::Image,
    }
}

fn type_label(kind: ClipboardKind) -> &'static str {
    kind.label()
}

fn link_domain(url: &str) -> String {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    rest.split(['/', '?', '#'])
        .next()
        .unwrap_or(rest)
        .to_owned()
}

fn info_row(label: &str, value: impl Into<SharedString>, theme: Theme) -> Div {
    div()
        .w_full()
        .flex()
        .items_center()
        .justify_between()
        .gap_4()
        .py(px(7.))
        .border_b_1()
        .border_color(theme.border.opacity(0.45))
        .child(
            div()
                .text_xs()
                .text_color(theme.muted_text)
                .child(label.to_owned()),
        )
        .child(
            div()
                .text_xs()
                .text_color(theme.text)
                .truncate()
                .child(value.into()),
        )
}

/// The “All Types” dropdown shown at the right of the clipboard header.
pub(crate) fn header_dropdown(
    launcher: &Launcher,
    palette: Palette,
    cx: &mut Context<Launcher>,
) -> Div {
    let theme = palette.theme;
    let filter = launcher
        .clipboard_type_filter()
        .unwrap_or(ClipboardTypeFilter::All);
    let open = launcher.clipboard_type_open();
    let button = div()
        .id("clipboard-type")
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .h(px(34.))
        .px_3()
        .rounded(px(7.))
        .border_1()
        .border_color(if open { theme.accent } else { theme.border })
        .bg(if open {
            theme.surface_raised
        } else {
            theme.surface
        })
        .text_xs()
        .text_color(theme.text)
        .cursor_pointer()
        .hover(|el| el.bg(theme.surface_raised))
        .on_click(cx.listener(|this, _, _, cx| {
            this.toggle_clipboard_type_menu();
            cx.notify();
        }))
        .child(icon(Icon::Layers, 14., palette.subtle))
        .child(filter.label())
        .child(icon(Icon::ChevronDown, 12., palette.subtle));
    let menu = div()
        .id("clipboard-type-menu")
        .absolute()
        .top(px(40.))
        .right_0()
        .w(px(164.))
        .rounded(px(8.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.surface_raised)
        .p_1()
        .occlude()
        .children(
            [
                ClipboardTypeFilter::All,
                ClipboardTypeFilter::Text,
                ClipboardTypeFilter::Link,
                ClipboardTypeFilter::Image,
            ]
            .into_iter()
            .map(|candidate| {
                let selected = candidate == filter;
                div()
                    .id(SharedString::from(format!(
                        "clipboard-type-{}",
                        candidate.label()
                    )))
                    .flex()
                    .items_center()
                    .justify_between()
                    .px_2()
                    .py_2()
                    .rounded(px(6.))
                    .when(selected, |el| el.bg(theme.accent.opacity(0.16)))
                    .hover(|el| el.bg(theme.surface))
                    .cursor_pointer()
                    .text_xs()
                    .child(candidate.label())
                    .when(selected, |el| {
                        el.child(icon(Icon::Right, 12., theme.accent))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_clipboard_type_filter(candidate, cx);
                        cx.notify();
                    }))
            }),
        );

    div()
        .relative()
        .flex_none()
        .child(button)
        .when(open, |el| el.child(deferred(menu).with_priority(10)))
}

/// Full split body: grouped list on the left, preview + Information on the right.
pub(crate) fn body(launcher: &Launcher, palette: Palette, cx: &mut Context<Launcher>) -> Div {
    let theme = palette.theme;
    let Some(FeatureMode::Clipboard(mode)) = launcher.local.mode.as_ref() else {
        return div();
    };
    let now = mode.now();
    let rows: Vec<ClipboardRow> = mode.visible_rows().cloned().collect();
    let selected_id = mode.selected().map(|row| row.id);
    let preview = mode.preview().cloned();
    let filter = mode.type_filter();
    let empty_hint = match filter {
        ClipboardTypeFilter::All => "Copy text in another application to start history.",
        ClipboardTypeFilter::Text => "No text entries yet.",
        ClipboardTypeFilter::Link => "No HTTP(S) link entries yet.",
        ClipboardTypeFilter::Image => {
            "Image capture is not implemented in this build. Only text entries can be recorded."
        }
    };

    let list = div()
        .id("clipboard-list")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .py_1()
        .children({
            let mut children = Vec::new();
            let mut last_day: Option<String> = None;
            for (index, row) in rows.iter().enumerate() {
                let day = day_label(row.captured_at, now);
                if last_day.as_deref() != Some(day.as_str()) {
                    children.push(
                        div()
                            .px_4()
                            .pt(px(10.))
                            .pb_1()
                            .text_xs()
                            .text_color(theme.muted_text)
                            .child(day.clone())
                            .into_any_element(),
                    );
                    last_day = Some(day);
                }
                let selected = selected_id == Some(row.id);
                let glyph = type_icon(row.kind);
                let row_id = SharedString::from(format!("clipboard-row:{}", row.id));
                children.push(
                    div()
                        .id(row_id)
                        .mx_2()
                        .h(px(34.))
                        .flex()
                        .items_center()
                        .gap_3()
                        .px_3()
                        .rounded(px(7.))
                        .when(selected, |el| el.bg(theme.surface_raised))
                        .hover(|el| el.bg(theme.surface))
                        .cursor_pointer()
                        .text_sm()
                        .child(icon(
                            glyph,
                            15.,
                            if selected {
                                theme.accent
                            } else {
                                palette.subtle
                            },
                        ))
                        .child(div().flex_1().min_w_0().truncate().child(row.label.clone()))
                        .when(row.pinned, |el| {
                            el.child(icon(Icon::Pin, 12., palette.subtle))
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.select_feature_row(index, cx);
                            crate::compat::focus(window, &this.input.focus_handle(cx), cx);
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
            children
        });

    let empty = rows.is_empty().then(|| {
        empty_state(
            match filter {
                ClipboardTypeFilter::Image => Icon::Image,
                ClipboardTypeFilter::Link => Icon::Link,
                _ => Icon::Clipboard,
            },
            "No clipboard entries",
            empty_hint,
            palette,
        )
    });

    let left = div()
        .w(px(292.))
        .flex_none()
        .h_full()
        .border_r_1()
        .border_color(theme.border)
        .flex()
        .flex_col()
        .when_some(empty, |el, node| el.child(node))
        .when(!rows.is_empty(), |el| el.child(list));

    let right = div()
        .relative()
        .flex_1()
        .min_w_0()
        .h_full()
        .flex()
        .flex_col()
        .justify_between()
        .child(preview_pane(preview.as_ref(), palette))
        .child(information(preview.as_ref(), palette, now))
        .when(launcher.clipboard_menu_open(), |el| {
            el.child(deferred(action_menu(launcher, palette, cx)).with_priority(11))
        });

    div()
        .flex_1()
        .min_h_0()
        .h_full()
        .flex()
        .child(left)
        .child(right)
}

fn preview_pane(preview: Option<&ClipboardPreview>, palette: Palette) -> Div {
    let theme = palette.theme;
    let Some(preview) = preview else {
        return div()
            .flex_1()
            .min_h_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .text_sm()
                    .text_color(theme.muted_text)
                    .child("Select an entry to preview it"),
            );
    };
    let content: AnyElement = match preview.kind {
        ClipboardKind::Text => div()
            .id("clipboard-text-preview")
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .p_5()
            .font_family(visual::MONO)
            .text_size(px(13.))
            .line_height(px(21.))
            .text_color(theme.text)
            .child(preview.text.clone())
            .into_any_element(),
        ClipboardKind::Link => {
            let url = preview
                .url
                .clone()
                .unwrap_or_else(|| preview.text.lines().next().unwrap_or_default().to_owned());
            let domain = link_domain(&url);
            let path = url
                .split_once(&domain)
                .map(|(_, rest)| rest.to_owned())
                .unwrap_or_default();
            let link = preview.link.as_ref();
            let title = link
                .and_then(|link| link.title.clone())
                .filter(|value| !value.trim().is_empty())
                .unwrap_or_else(|| domain.clone());
            let description = link.and_then(|link| link.description.clone());
            let site_name = link.and_then(|link| link.site_name.clone());
            let banner_size = link.and_then(|link| link.image.as_ref()).map(|image| {
                let aspect = image.width.max(1) as f32 / image.height.max(1) as f32;
                let height = 240.0_f32.min(470.0 / aspect);
                (height * aspect, height)
            });
            let banner = link
                .and_then(|link| link.image.as_ref())
                .zip(banner_size)
                .map(|(image, (width, height))| {
                    div().w(px(width)).h(px(height)).overflow_hidden().child(
                        img(std::sync::Arc::new(GpuiImage::from_bytes(
                            GpuiImageFormat::Png,
                            image.png.clone(),
                        )))
                        .size_full()
                        .rounded(px(10.))
                        .object_fit(ObjectFit::Contain),
                    )
                });
            let has_banner = banner.is_some();
            let card_width = banner_size.map_or(448.0, |(width, _)| width);
            let badge = link
                .and_then(|link| link.favicon.as_ref())
                .map(|image| {
                    img(std::sync::Arc::new(GpuiImage::from_bytes(
                        GpuiImageFormat::Png,
                        image.png.clone(),
                    )))
                    .size(px(40.))
                    .rounded(px(8.))
                    .object_fit(ObjectFit::Contain)
                    .into_any_element()
                })
                .unwrap_or_else(|| tile(Icon::Link, 40., palette).into_any_element());
            let status = match link.map(|link| &link.status) {
                Some(LinkPreviewStatus::Loading) => Some("Loading preview…".to_owned()),
                Some(LinkPreviewStatus::Failed(reason)) => {
                    Some(format!("Preview unavailable: {reason}"))
                }
                _ => None,
            };
            div()
                .id("clipboard-link-preview")
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_y_scroll()
                .p_2()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .w(px(card_width))
                        .rounded(px(12.))
                        .overflow_hidden()
                        .when(!has_banner, |el| {
                            el.bg(theme.surface).border_1().border_color(theme.border)
                        })
                        .when_some(banner, |el, banner| el.child(banner))
                        .when(!has_banner, |el| {
                            el.child(
                                div()
                                    .w_full()
                                    .h(px(72.))
                                    .bg(gpui::linear_gradient(
                                        135.,
                                        gpui::linear_color_stop(theme.accent.opacity(0.35), 0.),
                                        gpui::linear_color_stop(theme.surface_raised, 1.),
                                    ))
                                    .flex()
                                    .items_end()
                                    .px_4()
                                    .pb_3()
                                    .child(badge),
                            )
                        })
                        .when(!has_banner, |el| {
                            el.child(
                                div()
                                    .p_3()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .when_some(site_name, |el, name| {
                                        el.child(
                                            div()
                                                .text_xs()
                                                .text_color(theme.muted_text)
                                                .child(name),
                                        )
                                    })
                                    .child(div().text_size(px(20.)).truncate().child(title))
                                    .when_some(description, |el, description| {
                                        el.child(
                                            div()
                                                .text_sm()
                                                .text_color(theme.muted_text)
                                                .line_height(px(18.))
                                                .max_h(px(36.))
                                                .overflow_hidden()
                                                .child(description),
                                        )
                                    })
                                    .child(
                                        div()
                                            .mt_1()
                                            .text_xs()
                                            .text_color(theme.muted_text)
                                            .truncate()
                                            .child(if path.is_empty() {
                                                url.clone()
                                            } else {
                                                format!("{domain}{path}")
                                            }),
                                    )
                                    .when_some(status, |el, status| {
                                        el.child(
                                            div()
                                                .mt_1()
                                                .flex()
                                                .items_center()
                                                .gap_2()
                                                .text_xs()
                                                .text_color(theme.muted_text)
                                                .child(icon(Icon::Info, 12., palette.subtle))
                                                .child(status),
                                        )
                                    }),
                            )
                        }),
                )
                .into_any_element()
        }
        ClipboardKind::Image => {
            let image = preview.image.as_ref();
            let content = image
                .map(|image| {
                    img(std::sync::Arc::new(GpuiImage::from_bytes(
                        GpuiImageFormat::Png,
                        image.png.clone(),
                    )))
                    .max_w(px(440.))
                    .max_h(px(230.))
                    .object_fit(ObjectFit::Contain)
                    .rounded(px(8.))
                    .into_any_element()
                })
                .unwrap_or_else(|| {
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap_3()
                        .child(tile(Icon::Image, 48., palette))
                        .child(
                            div()
                                .text_sm()
                                .text_color(theme.muted_text)
                                .child("Image preview is unavailable."),
                        )
                        .into_any_element()
                });
            div()
                .id("clipboard-image-preview")
                .flex_1()
                .min_h_0()
                .min_w_0()
                .overflow_y_scroll()
                .p_3()
                .flex()
                .items_center()
                .justify_center()
                .child(content)
                .into_any_element()
        }
    };
    div()
        .flex_1()
        .min_h_0()
        .w_full()
        .min_w_0()
        .flex()
        .child(content)
}

fn information(preview: Option<&ClipboardPreview>, palette: Palette, now: u64) -> AnyElement {
    let theme = palette.theme;
    let mut rows: Vec<Div> = Vec::new();
    if let Some(preview) = preview {
        if let Some(source) = &preview.source {
            rows.push(info_row("Source", source.clone(), theme));
        }
        rows.push(info_row("Type", type_label(preview.kind), theme));
        if preview.kind != ClipboardKind::Image {
            rows.push(info_row(
                "Characters",
                preview.characters.to_string(),
                theme,
            ));
            rows.push(info_row("Words", preview.words.to_string(), theme));
        }
        if let Some((width, height)) = preview.dimensions {
            rows.push(info_row("Dimensions", format!("{width}×{height}"), theme));
        }
        if preview.kind == ClipboardKind::Link {
            let url = preview
                .url
                .clone()
                .unwrap_or_else(|| preview.text.lines().next().unwrap_or_default().to_owned());
            rows.push(info_row("URL", url, theme));
        }
        rows.push(info_row("Copied", preview.copied_label(now), theme));
        if preview.truncated {
            rows.push(info_row(
                "Preview",
                format!("truncated at {MAX_CLIPBOARD_PREVIEW_CHARS} characters"),
                theme,
            ));
        }
    }

    div()
        .id("clipboard-information")
        .w_full()
        .flex_none()
        .flex()
        .flex_col()
        .max_h(px(180.))
        .overflow_y_scroll()
        .border_t_1()
        .border_color(theme.border)
        .px_5()
        .pb_3()
        .child(
            div()
                .pt_3()
                .pb_1()
                .text_xs()
                .text_color(theme.muted_text)
                .child("Information"),
        )
        .children(rows)
        .into_any_element()
}

fn action_menu(launcher: &Launcher, palette: Palette, cx: &mut Context<Launcher>) -> AnyElement {
    let theme = palette.theme;
    let items = launcher.clipboard_menu_items();
    let selected = launcher.local.clipboard_menu.unwrap_or(0);
    div()
        .id("clipboard-actions")
        .absolute()
        .top(px(8.))
        .right(px(8.))
        .w(px(224.))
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
                    let selected = index == selected;
                    div()
                        .id(SharedString::from(format!("clipboard-action:{index}")))
                        .flex()
                        .items_center()
                        .justify_between()
                        .px_2()
                        .py_2()
                        .rounded(px(6.))
                        .when(selected, |el| el.bg(theme.accent.opacity(0.16)))
                        .hover(|el| el.bg(theme.surface))
                        .cursor_pointer()
                        .text_xs()
                        .child(label)
                        .when(selected, |el| {
                            el.child(icon(Icon::Right, 12., theme.accent))
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.local.clipboard_menu = Some(index);
                            this.execute_clipboard_menu(window, cx);
                            cx.notify();
                        }))
                }),
        )
        .into_any_element()
}

/// Clipboard-specific footer with the History label and Paste/Actions hints.
pub(crate) fn footer(launcher: &Launcher, palette: Palette, cx: &mut Context<Launcher>) -> Div {
    let theme = palette.theme;
    let status = match launcher.local.mode.as_ref() {
        Some(FeatureMode::Clipboard(mode)) => match mode.status() {
            crate::views::clipboard::ClipboardStatus::Message(message) => Some(message.clone()),
            _ => None,
        },
        _ => None,
    };
    let paste = div()
        .id("clipboard-paste")
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .h(px(28.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|el| el.bg(palette.hover))
        .on_click(cx.listener(|this, _, window, cx| {
            this.feature_activate(window, cx);
        }))
        .child(div().text_xs().text_color(theme.text).child("Paste"))
        .child(keys(&["↵"], palette));
    let actions = div()
        .id("clipboard-actions-button")
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .h(px(28.))
        .rounded(px(6.))
        .cursor_pointer()
        .hover(|el| el.bg(palette.hover))
        .on_click(cx.listener(|this, _, _, cx| {
            this.toggle_clipboard_menu();
            cx.notify();
        }))
        .child(div().text_xs().text_color(theme.text).child("Actions"))
        .child(keys(&["Ctrl", "K"], palette));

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
                .gap_2()
                .child(icon(Icon::Clipboard, 16., palette.subtle))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.text)
                        .child("Clipboard History"),
                )
                .when_some(status, |el, status| {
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
                .child(paste)
                .child(actions),
        )
}
