use ansa_platform_api::window::management::Operation;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
use ansa_platform_api::window::management::Region;
#[cfg(windows)]
use ansa_platform_api::window::management::{self, Target};
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
use gpui::AnyElement;
use gpui::{Div, FontWeight};

use crate::feature_mode::FeatureMode;
use crate::result_presentation::window_glyph;
use crate::views::windows::WindowMode;
use crate::visual::{self, Palette};
use crate::*;

#[derive(Clone, Copy, Debug)]
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(crate) enum MenuAction {
    Apply(Operation),
    Layouts,
    Displays,
    #[cfg(target_os = "linux")]
    Workspaces,
    #[cfg(target_os = "linux")]
    SwitchWorkspaces,
    #[cfg(target_os = "linux")]
    SwitchWorkspace(ansa_platform_api::window::management::X11WorkspaceSelection),
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Grid,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    WindowSettings,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    SaveGrid,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    SetPreference(WindowPreference),
    #[cfg(windows)]
    Configure,
    #[cfg(windows)]
    Favorite,
    #[cfg(windows)]
    Settings,
    #[cfg(windows)]
    Duplicate,
    #[cfg(windows)]
    RunCommand,
    #[cfg(windows)]
    Geometry(bool),
}

#[derive(Debug)]
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(crate) struct WindowMenu {
    #[cfg(windows)]
    pub(crate) target: Option<Target>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) target: Option<crate::feature_mode::UnixWindowTarget>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(crate) grid: Option<GridSelection>,
    #[cfg(windows)]
    pub(crate) command: Option<String>,
    pub(crate) title: String,
    pub(crate) selected: usize,
    pub(crate) scroll: gpui::ScrollHandle,
    pub(crate) items: Vec<(String, MenuAction)>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl WindowMenu {
    pub(crate) fn unix(
        target: crate::feature_mode::UnixWindowTarget,
        title: String,
        ids: &[&str],
    ) -> Self {
        let mut items = vec![("Focus Window".into(), MenuAction::Apply(Operation::Focus))];
        if !ids.is_empty() {
            items.push(("Apply Window Layout…".into(), MenuAction::Layouts));
            items.push(("Move to Display…".into(), MenuAction::Displays));
            items.push((
                "Window Management Settings…".into(),
                MenuAction::WindowSettings,
            ));
        }
        if ids.contains(&"left-half") {
            items.push(("Window Grid…".into(), MenuAction::Grid));
        }
        #[cfg(target_os = "linux")]
        if ids.contains(&"move-to-workspace") {
            items.push(("Move Window to Workspace…".into(), MenuAction::Workspaces));
        }
        #[cfg(target_os = "linux")]
        if ids.contains(&"switch-workspace") {
            use ansa_platform_api::window::management::X11WorkspaceSelection::Step;
            items.extend([
                ("Switch to Workspace…".into(), MenuAction::SwitchWorkspaces),
                (
                    "Next Workspace".into(),
                    MenuAction::SwitchWorkspace(Step(1)),
                ),
                (
                    "Previous Workspace".into(),
                    MenuAction::SwitchWorkspace(Step(-1)),
                ),
            ]);
        }
        for id in [
            "maximize",
            "minimize",
            "restore",
            "center",
            "undo",
            "topmost",
            "fullscreen",
            "next-workspace",
            "previous-workspace",
            "close",
        ] {
            if ids.contains(&id)
                && let Some(definition) = ansa_platform_api::window::management::command(id)
            {
                items.push((
                    definition.title.into(),
                    MenuAction::Apply(definition.operation),
                ));
            }
        }
        Self {
            target: Some(target),
            grid: None,
            title,
            selected: 0,
            scroll: gpui::ScrollHandle::new(),
            items,
        }
    }

    pub(crate) fn unix_settings(settings: &ansa_alpha::window_settings::WindowSettings) -> Self {
        use WindowPreference::*;
        let toggles = [
            ("Cycle Fractions", settings.cycle_fractions, CycleFractions),
            ("Cycle Displays", settings.cycle_displays, CycleDisplays),
            (
                "Scale Across Displays",
                settings.scale_on_display,
                ScaleDisplays,
            ),
        ];
        let mut items = toggles
            .into_iter()
            .map(|(name, enabled, preference)| {
                let action = if enabled { "Turn Off" } else { "Turn On" };
                (
                    format!("{action} {name}"),
                    MenuAction::SetPreference(preference),
                )
            })
            .collect::<Vec<_>>();
        items.push((
            "Disable Window Gaps".into(),
            MenuAction::SetPreference(Gaps(0)),
        ));
        for size in [4, 8, 16, 24] {
            items.push((
                format!("Set Window Gaps to {size} px"),
                MenuAction::SetPreference(Gaps(size)),
            ));
        }
        let gaps = if settings.gaps_enabled {
            let [horizontal, vertical, edge_x, edge_y] = settings.gaps;
            format!("Gaps {horizontal}/{vertical} · Edges {edge_x}/{edge_y} px")
        } else {
            "Gaps Off".into()
        };
        Self {
            target: None,
            grid: None,
            title: format!("Window Settings · {gaps}"),
            selected: 0,
            scroll: gpui::ScrollHandle::new(),
            items,
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[derive(Clone, Copy, Debug)]
pub(crate) enum WindowPreference {
    CycleFractions,
    CycleDisplays,
    ScaleDisplays,
    Gaps(u16),
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl WindowPreference {
    pub(crate) fn apply(self, settings: &mut ansa_alpha::window_settings::WindowSettings) {
        match self {
            Self::CycleFractions => {
                settings.cycle_fractions = !settings.cycle_fractions;
                if settings.cycle_fractions {
                    settings.cycle_displays = false;
                }
            }
            Self::CycleDisplays => {
                settings.cycle_displays = !settings.cycle_displays;
                if settings.cycle_displays {
                    settings.cycle_fractions = false;
                }
            }
            Self::ScaleDisplays => settings.scale_on_display = !settings.scale_on_display,
            Self::Gaps(pixels) => {
                settings.gaps_enabled = pixels != 0;
                if settings.gaps_enabled {
                    settings.gaps = [pixels; 4];
                }
            }
        }
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GridSelection {
    pub(crate) anchor: [u8; 2],
    pub(crate) cursor: [u8; 2],
    pub(crate) extending: bool,
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
impl GridSelection {
    pub(crate) fn select(&mut self, cell: [u8; 2]) {
        self.cursor = cell;
        if !self.extending {
            self.anchor = cell;
        }
        self.extending = !self.extending;
    }

    pub(crate) fn region(self) -> Region {
        let [ax, ay] = self.anchor;
        let [x, y] = self.cursor;
        Region::from_edges([
            ax.min(x) * 20,
            ay.min(y) * 30,
            (ax.max(x) + 1) * 20,
            (ay.max(y) + 1) * 30,
        ])
        .expect("bounded window grid coordinates")
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(crate) fn grid_cells(
    active: Option<[u8; 4]>,
    palette: Palette,
    cx: &mut Context<Launcher>,
    select: fn(&mut Launcher, [u8; 2], &mut Window, &mut Context<Launcher>),
) -> Div {
    div().flex().flex_col().gap_1().children(
        (0..4u8)
            .map(|y| {
                div().flex().gap_1().children(
                    (0..6u8)
                        .map(|x| {
                            let selected = active.is_some_and(|[l, t, r, b]| {
                                x * 20 >= l && (x + 1) * 20 <= r && y * 30 >= t && (y + 1) * 30 <= b
                            });
                            div()
                                .id(("grid-cell", usize::from(y * 6 + x)))
                                .size(px(20.))
                                .rounded(px(3.))
                                .border_1()
                                .border_color(palette.line)
                                .bg(if selected {
                                    palette.accent_text.opacity(0.55)
                                } else {
                                    palette.theme.surface
                                })
                                .hover(|el| el.border_color(palette.accent_text))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    select(this, [x, y], window, cx)
                                }))
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<Vec<_>>(),
    )
}

#[cfg(windows)]
impl WindowMenu {
    pub(crate) fn new(target: Option<Target>, title: String) -> Self {
        let items = [
            ("Focus Window", MenuAction::Apply(Operation::Focus)),
            ("Apply Window Layout…", MenuAction::Layouts),
            ("Maximize Window", MenuAction::Apply(Operation::Maximize)),
            ("Minimize Window", MenuAction::Apply(Operation::Minimize)),
            ("Restore Window", MenuAction::Apply(Operation::Restore)),
            ("Resize Window…", MenuAction::Geometry(true)),
            ("Move Window…", MenuAction::Geometry(false)),
            (
                "Restore Previous Size and Position",
                MenuAction::Apply(Operation::Undo),
            ),
            (
                "Center Window",
                MenuAction::Apply(Operation::Move(
                    management::Anchor::Center,
                    management::Anchor::Center,
                )),
            ),
            ("Move to Display…", MenuAction::Displays),
            (
                "Toggle Always on Top",
                MenuAction::Apply(Operation::ToggleTopmost),
            ),
            ("Close Window", MenuAction::Apply(Operation::Close)),
        ]
        .into_iter()
        .map(|(label, action)| (label.into(), action))
        .collect();
        Self {
            target,
            command: None,
            title,
            selected: 0,
            scroll: gpui::ScrollHandle::new(),
            items,
        }
    }

    pub(crate) fn command(
        id: String,
        title: String,
        primary: &'static str,
        duplicate: bool,
        favorite: bool,
    ) -> Self {
        let mut items = vec![
            (primary.into(), MenuAction::RunCommand),
            ("Configure Alias and Hotkey".into(), MenuAction::Configure),
            (
                if favorite {
                    "Remove from Favorites"
                } else {
                    "Add to Favorites"
                }
                .into(),
                MenuAction::Favorite,
            ),
        ];
        if duplicate {
            items.push(("Duplicate as Custom Command".into(), MenuAction::Duplicate));
        }
        items.push(("Window Management Settings".into(), MenuAction::Settings));
        Self {
            target: None,
            command: Some(id),
            title,
            selected: 0,
            scroll: gpui::ScrollHandle::new(),
            items,
        }
    }
}

fn operation_tile(operation: Operation, size: f32, palette: Palette) -> Div {
    operation.preview().map_or_else(
        || visual::tile(window_glyph(operation), size, palette),
        |region| visual::window_layout_tile(region, size, palette),
    )
}

pub(crate) fn body(
    launcher: &Launcher,
    mode: &WindowMode,
    palette: Palette,
    window: &mut Window,
    cx: &mut Context<Launcher>,
) -> Div {
    let title = if mode.catalog {
        "Window Management"
    } else {
        "Switch Windows"
    };
    let mut family = "";
    let text_width = (window.viewport_size().width - px(190.)).max(px(60.));
    let icons = launcher.data_dir.join("icons");
    let rows = mode.rows().iter().enumerate().map(|(index, row)| {
        let selected = mode.selected().is_some_and(|item| item.id == row.id);
        let group = if row.frequent && mode.query().is_empty() {
            "Frequently Used"
        } else {
            &row.display
        };
        let show_family = mode.catalog && family != group;
        family = group;
        let artwork = row.operation.map_or_else(
            || {
                visual::command_tile(
                    if mode.catalog {
                        Icon::WindowLayout
                    } else {
                        Icon::Windows
                    },
                    row.icon_source.as_deref(),
                    &icons,
                    30.,
                    palette,
                    window,
                    cx,
                )
            },
            |operation| operation_tile(operation, 30., palette),
        );
        let subtitle = if row.focused {
            format!("{} · Previous window", row.app)
        } else if !row.state.is_empty() && row.state != "normal" {
            format!("{} · {}", row.app, row.state)
        } else {
            row.app.clone()
        };
        div()
            .when(show_family, |el| {
                el.child(heading(group.to_owned(), palette))
            })
            .child(
                div()
                    .id(("window-row", index))
                    .h(px(44.))
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_2()
                    .rounded(px(6.))
                    .when(selected, |el| el.bg(palette.theme.surface_raised))
                    .hover(|el| el.bg(palette.theme.surface_raised))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(FeatureMode::Windows(mode)) = this.local.mode.as_mut() {
                            mode.select_index(index);
                        }
                        this.feature_activate(window, cx);
                    }))
                    .child(artwork)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .line_height(px(17.))
                            .child(
                                div()
                                    .w(text_width)
                                    .truncate()
                                    .text_sm()
                                    .child(row.title.clone()),
                            )
                            .child(
                                div()
                                    .w(text_width)
                                    .truncate()
                                    .text_xs()
                                    .text_color(palette.subtle)
                                    .child(subtitle),
                            ),
                    )
                    .when(!mode.catalog || !row.shortcut.is_empty(), |el| {
                        el.child(
                            div()
                                .flex_none()
                                .text_xs()
                                .text_color(palette.subtle)
                                .child(if mode.catalog {
                                    row.shortcut.clone()
                                } else {
                                    row.display.clone()
                                }),
                        )
                    }),
            )
    });
    div()
        .relative()
        .size_full()
        .flex()
        .flex_col()
        .child(heading(title, palette))
        .child(
            div()
                .id("window-surface-list")
                .track_scroll(&launcher.collection_scroll)
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px_2()
                .pb_2()
                .when(mode.rows().is_empty(), |el| {
                    let message = if mode.query().is_empty() {
                        mode.status()
                    } else {
                        "No matching results"
                    };
                    el.child(
                        div()
                            .p_4()
                            .text_sm()
                            .text_color(palette.subtle)
                            .child(message.to_owned()),
                    )
                })
                .children(rows),
        )
}

fn heading(title: impl Into<SharedString>, palette: Palette) -> Div {
    div()
        .px_3()
        .py_1()
        .text_xs()
        .font_weight(FontWeight::MEDIUM)
        .text_color(palette.subtle)
        .child(title.into())
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(crate) fn panel(
    launcher: &Launcher,
    menu: &WindowMenu,
    palette: Palette,
    cx: &mut Context<Launcher>,
) -> AnyElement {
    let rows = launcher.window_menu_items();
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let grid = menu.grid.map(|grid| {
        div()
            .px_2()
            .py_2()
            .child(grid_cells(
                Some(grid.region().edges()),
                palette,
                cx,
                Launcher::select_unix_grid_cell,
            ))
            .child(
                div()
                    .pt_1()
                    .text_xs()
                    .text_color(palette.subtle)
                    .child("Click two corners, then Apply Grid."),
            )
    });
    #[cfg(windows)]
    let grid = None::<Div>;
    gpui::deferred(
        div()
            .id("window-action-popover")
            .absolute()
            .right(px(12.))
            .bottom(px(8.))
            .w(px(320.))
            .rounded(px(10.))
            .border_1()
            .border_color(palette.line)
            .bg(palette.theme.surface)
            .shadow_lg()
            .occlude()
            .p_1()
            .child(heading(menu.title.clone(), palette))
            .when_some(grid, |el, grid| el.child(grid))
            .child(
                div()
                    .h(px(35.))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .border_b_1()
                    .border_color(palette.line)
                    .child(visual::icon(Icon::Search, 14., palette.subtle))
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(launcher.action_input.clone()),
                    ),
            )
            .child(
                div()
                    .id("window-action-list")
                    .track_scroll(&menu.scroll)
                    .max_h(px(228.))
                    .overflow_y_scroll()
                    .when(rows.is_empty(), |el| {
                        el.child(heading("No matching actions", palette))
                    })
                    .children(
                        rows.into_iter()
                            .enumerate()
                            .map(|(index, (title, action))| {
                                let artwork = match action {
                                    MenuAction::Apply(operation) => {
                                        operation_tile(operation, 24., palette)
                                    }
                                    MenuAction::Layouts => {
                                        visual::tile(Icon::WindowLayout, 24., palette)
                                    }
                                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                                    MenuAction::Grid => {
                                        visual::tile(Icon::WindowLayout, 24., palette)
                                    }
                                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                                    MenuAction::SaveGrid => visual::tile(Icon::Copy, 24., palette),
                                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                                    MenuAction::SetPreference(_) => {
                                        visual::tile(Icon::Settings, 24., palette)
                                    }
                                    MenuAction::Displays => {
                                        visual::tile(Icon::WindowDisplay, 24., palette)
                                    }
                                    #[cfg(any(target_os = "linux", target_os = "macos"))]
                                    MenuAction::WindowSettings => {
                                        visual::tile(Icon::Settings, 24., palette)
                                    }
                                    #[cfg(target_os = "linux")]
                                    MenuAction::Workspaces
                                    | MenuAction::SwitchWorkspaces
                                    | MenuAction::SwitchWorkspace(_) => {
                                        visual::tile(Icon::WindowMove, 24., palette)
                                    }
                                    #[cfg(windows)]
                                    MenuAction::Configure | MenuAction::Settings => {
                                        visual::tile(Icon::Settings, 24., palette)
                                    }
                                    #[cfg(windows)]
                                    MenuAction::Favorite => visual::tile(Icon::Pin, 24., palette),
                                    #[cfg(windows)]
                                    MenuAction::Duplicate => visual::tile(Icon::Copy, 24., palette),
                                    #[cfg(windows)]
                                    MenuAction::Geometry(_) => {
                                        visual::tile(Icon::WindowMove, 24., palette)
                                    }
                                    #[cfg(windows)]
                                    MenuAction::RunCommand => {
                                        visual::tile(Icon::Play, 24., palette)
                                    }
                                };
                                div()
                                    .id(("window-action", index))
                                    .h(px(32.))
                                    .flex()
                                    .items_center()
                                    .gap_2()
                                    .px_2()
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .hover(|el| el.bg(palette.theme.surface_raised))
                                    .when(menu.selected == index, |el| {
                                        el.bg(palette.theme.surface_raised)
                                    })
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if let Some(menu) = this.local.window_menu.as_mut() {
                                            menu.selected = index;
                                        }
                                        this.execute_feature_menu(window, cx);
                                    }))
                                    .child(artwork)
                                    .child(div().w(px(258.)).truncate().text_sm().child(title))
                            }),
                    ),
            ),
    )
    .with_priority(2)
    .into_any_element()
}
