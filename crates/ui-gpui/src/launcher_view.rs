use super::*;
use gpui::{Div, FontWeight, Hsla, SharedString, Stateful, div};
use visual::{Icon, Palette, SANS, command_tile, icon, keys, tile};

pub(super) fn control(id: &'static str, palette: Palette) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .flex_none()
        .gap(px(6.))
        .h(px(28.))
        .px_2()
        .rounded(px(6.))
        .cursor_pointer()
        .text_color(palette.theme.muted_text)
        .hover(|style| style.bg(palette.hover).text_color(palette.theme.text))
        .active(|style| style.bg(palette.theme.surface_raised))
}

pub(super) fn icon_control(
    id: &'static str,
    glyph: Icon,
    color: Hsla,
    palette: Palette,
) -> Stateful<Div> {
    control(id, palette)
        .size(px(28.))
        .px_0()
        .child(icon(glyph, 16., color))
}

pub(super) fn empty_state(
    glyph: Icon,
    title: &str,
    description: impl Into<SharedString>,
    palette: Palette,
) -> Div {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .px_8()
        .text_center()
        .child(div().mb_3().child(tile(glyph, 40., palette)))
        .child(
            div()
                .font_weight(FontWeight::MEDIUM)
                .child(title.to_owned()),
        )
        .child(
            div()
                .mt_1()
                .max_w(px(300.))
                .text_size(px(12.5))
                .line_height(px(19.))
                .text_color(palette.theme.muted_text)
                .child(description.into()),
        )
}

impl Launcher {
    pub(crate) fn result_artwork(
        &self,
        command: &Command,
        size: f32,
        palette: Palette,
        window: &mut Window,
        cx: &mut App,
    ) -> Div {
        #[cfg(windows)]
        if command.search_role == ansa_domain::SearchRole::WindowManagement
            && let Some(region) = self
                .local
                .window_config
                .settings
                .operation(command.id.local())
                .and_then(|operation| operation.preview())
        {
            return crate::visual::window_layout_tile(region, size, palette);
        }
        #[cfg(windows)]
        if command.search_role == ansa_domain::SearchRole::WindowManagement
            && let Some(region) = self
                .local
                .window_config
                .settings
                .presets
                .get(command.id.local())
                .and_then(|preset| {
                    ansa_platform_api::window::management::Region::from_edges(preset.edges)
                })
        {
            return crate::visual::window_layout_tile(region, size, palette);
        }
        if command.search_role == ansa_domain::SearchRole::WindowManagement
            && let Some(region) = ansa_platform_api::window::management::command(command.id.local())
                .and_then(|definition| definition.operation.preview())
        {
            return crate::visual::window_layout_tile(region, size, palette);
        }
        if let Some(image) = self.search_result_thumbnail(command) {
            return div()
                .size(px(size))
                .flex_none()
                .rounded(px(6.))
                .overflow_hidden()
                .bg(palette.theme.surface)
                .child(
                    gpui::img(image)
                        .size_full()
                        .object_fit(gpui::ObjectFit::Contain),
                );
        }
        command_tile(
            result_presentation::command(command).glyph,
            self.icon_sources.get(&command.id).map(String::as_str),
            &self.data_dir.join("icons"),
            size,
            palette,
            window,
            cx,
        )
    }

    pub(super) fn actions_panel(
        &self,
        panel: &ActionPanel,
        palette: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = palette.theme;
        let token = panel.target().token();
        let target_changed = !panel.is_current(&self.engine);
        let (target_title, artwork) = match panel.target() {
            PanelTarget::Calculator { expression, .. } => {
                (expression.as_str(), tile(Icon::Calculator, 20., palette))
            }
            PanelTarget::Command { id, .. } => self
                .engine
                .results()
                .iter()
                .find(|command| &command.id == id)
                .map_or_else(
                    || ("Command unavailable", tile(Icon::Warning, 20., palette)),
                    |command| {
                        (
                            command.title.as_str(),
                            self.result_artwork(command, 20., palette, window, cx),
                        )
                    },
                ),
        };
        let menu = div()
            .id(SharedString::from(format!(
                "actions-menu:{}:{}",
                token.invocation(),
                token.revision()
            )))
            .absolute()
            .right_2()
            .bottom_2()
            .w((window.viewport_size().width - px(18.)).min(px(340.)))
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(12.))
            .bg(theme.surface)
            .border_1()
            .border_color(theme.border)
            .shadow_2xl()
            .occlude();
        #[cfg(feature = "upstream-candidate")]
        let menu = menu
            .role(Role::Menu)
            .aria_label("Actions")
            .aria_size_of_set(panel.visible_entries().len());

        menu.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py(px(10.))
                .border_b_1()
                .border_color(palette.line)
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .child(artwork)
                .child(div().min_w_0().truncate().child(target_title.to_owned())),
        )
        .when(target_changed, |el| {
            el.child(
                div()
                    .px_3()
                    .py_1()
                    .text_size(px(12.))
                    .text_color(theme.danger)
                    .child("Target changed · Esc to close"),
            )
        })
        .child(
            div()
                .p(px(6.))
                .children(
                    panel
                        .visible_entries()
                        .iter()
                        .enumerate()
                        .map(|(index, entry)| {
                            let action = entry.id;
                            let target = panel.target().clone();
                            let selected = panel.selected_index() == Some(index);
                            let glyph = match action {
                                ActionId::Primary => Icon::Open,
                                ActionId::CopyTarget => Icon::Copy,
                                ActionId::ToggleFavorite => Icon::Pin,
                                ActionId::ConfigureWindowCommand
                                | ActionId::WindowManagementSettings => Icon::Settings,
                                ActionId::DuplicateWindowCommand => Icon::Copy,
                            };
                            let row = div()
                                .id(SharedString::from(format!(
                                    "action:{}:{}:{}",
                                    action_slug(action),
                                    token.invocation(),
                                    token.revision()
                                )))
                                .h(px(32.))
                                .px_2()
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .text_size(px(13.))
                                .line_height(px(19.5))
                                .when(selected, |el| el.bg(theme.surface_raised))
                                .on_mouse_move(cx.listener(move |this, _, _, cx| {
                                    if this.is_composing(cx) {
                                        return;
                                    }
                                    if let Some(panel) = this.panel.as_mut()
                                        && panel.target().token() == token
                                        && panel.selected_id() != Some(action)
                                        && panel
                                            .visible_entries()
                                            .get(index)
                                            .is_some_and(|entry| entry.id == action)
                                    {
                                        panel.select_index(index);
                                        cx.notify();
                                    }
                                }))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if this
                                        .panel
                                        .as_ref()
                                        .is_some_and(|panel| panel.target() == &target)
                                    {
                                        this.execute_panel(Some(action), window, cx);
                                    }
                                }))
                                .child(icon(glyph, 16., theme.muted_text))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .child(entry.title.clone()),
                                )
                                .when_some(entry.shortcut.as_deref(), |el, shortcut| {
                                    let labels: Vec<_> = if shortcut == "Enter" {
                                        vec!["↵"]
                                    } else {
                                        shortcut.split('+').collect()
                                    };
                                    el.child(keys(&labels, palette))
                                });
                            #[cfg(feature = "upstream-candidate")]
                            let row = row
                                .role(Role::MenuItem)
                                .aria_label(entry.title.clone())
                                .aria_position_in_set(index);
                            row
                        }),
                )
                .when(panel.visible_entries().is_empty(), |el| {
                    el.child(
                        div()
                            .px_2()
                            .py_2()
                            .text_size(px(13.))
                            .text_color(theme.muted_text)
                            .child("No matching actions"),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .border_t_1()
                .border_color(palette.line)
                .child(icon(Icon::Search, 14., palette.subtle))
                .child(div().flex_1().min_w_0().child(self.action_input.clone())),
        )
    }
}

pub(super) struct Caption(pub &'static str, pub Theme);

impl Render for Caption {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(6.))
            .bg(self.1.surface)
            .border_1()
            .border_color(self.1.border)
            .font_family(SANS)
            .text_size(px(12.))
            .text_color(self.1.text)
            .child(self.0)
    }
}
