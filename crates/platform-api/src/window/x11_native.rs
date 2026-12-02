//! X11 implementation of the window contract using EWMH and RandR.
//!
//! Every request is a message to the window manager, not a guarantee. Focus,
//! state and geometry are read back after each request; a request without an
//! observed result is [`WindowOutcome::Unverified`].
//!
//! Wayland is rejected before any connection is opened. An XWayland `DISPLAY`
//! is not an X11 session, and this module never falls back to X11 when
//! `WAYLAND_DISPLAY` or a Wayland `XDG_SESSION_TYPE` is present.

use std::io::Read as _;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, MapState, Window,
};
use x11rb::rust_connection::RustConnection;

use super::management::{desktop_bounds, DesktopHistory, Operation, Placement, Preferences};
use super::x11_pure::{self, FrameExtents, X11State};
use super::{
    display_containing, fill_work, next_display, previous_display, sanitize_text, snap_bottom,
    snap_center, snap_left, snap_right, snap_top, WindowAction, WindowBounds, WindowCapabilities,
    WindowCapability, WindowError, WindowInfo, WindowOutcome, WindowState, WorkArea,
};
use crate::host_lifecycle::x11_transport::{self, DeadlineStream, X11_TIMEOUT};

#[path = "x11_native/snippet.rs"]
mod snippet;
pub use snippet::paste_x11_snippet;

const MAX_PROPERTY_LONGS: u32 = 4096;
const MAX_WINDOWS: usize = 4096;
const MAX_WORKSPACES: u32 = 256;
const RETRIES: usize = 8;
const RETRY_DELAY: Duration = Duration::from_millis(15);
/// Client geometry is confirmed within this many pixels. Frame decorations and
/// rounding can shift a client window by a few pixels.
const GEOMETRY_TOLERANCE: i32 = 8;
const STATIC_GRAVITY: u32 = 10;

/// Snapshot of a managed foreground window in a local X11 desktop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct X11PlacementTarget {
    id: Window,
    pid: u32,
    process_start: u64,
    class: String,
}

impl X11PlacementTarget {
    /// Opaque target window ID, scoped to the current X server.
    pub fn window_id(&self) -> u64 {
        u64::from(self.id)
    }
}

/// Capture before the launcher requests foreground. A successful probe with
/// no eligible window returns `None`; there is no fallback to another window.
pub fn capture_x11_placement_target() -> Result<Option<X11PlacementTarget>, WindowError> {
    let context = placement_context()?;
    let Some(id) = read_active_window(&context).filter(|id| *id != 0) else {
        return Ok(None);
    };
    let target = capture_managed(&context, id)?;
    Ok(target.filter(|_| read_active_window(&context) == Some(id)))
}

pub fn capture_x11_window(
    id: u64,
    expected_pid: u32,
) -> Result<Option<X11PlacementTarget>, WindowError> {
    let window = u32::try_from(id).map_err(|_| WindowError::NotFound { id })?;
    Ok(capture_managed(&placement_context()?, window)?.filter(|target| target.pid == expected_pid))
}

pub fn x11_work_areas() -> Result<Vec<WorkArea>, WindowError> {
    Ok(work_areas(&placement_context()?))
}

/// Ordered EWMH desktop names; entries use zero-based native indices.
#[derive(Debug)]
pub struct X11Workspaces {
    pub names: Vec<String>,
    pub current: u32,
}

#[derive(Clone, Copy, Debug)]
pub enum X11WorkspaceSelection {
    Index(u32),
    Step(i32),
}

pub fn x11_workspaces() -> Result<X11Workspaces, WindowError> {
    let context = placement_context()?;
    let count = workspace_count(&context).ok_or_else(workspaces_unavailable)?;
    let current = current_workspace(&context, count).ok_or_else(workspaces_unavailable)?;
    let property = get_typed_property(
        &context,
        context.root,
        context.atoms.net_desktop_names,
        context.atoms.utf8_string,
        8,
    )
    .unwrap_or_default();
    let mut names = property
        .as_deref()
        .unwrap_or_default()
        .split(|&byte| byte == 0);
    let names = (0..count)
        .map(|index| {
            let name = names
                .next()
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .map(|name| sanitize_text(name, 120))
                .unwrap_or_default();
            if name.trim().is_empty() {
                format!("Workspace {}", index + 1)
            } else {
                name
            }
        })
        .collect();
    Ok(X11Workspaces { names, current })
}

pub fn switch_x11_workspace(
    selection: X11WorkspaceSelection,
) -> Result<WindowOutcome, WindowError> {
    let context = placement_context()?;
    if !supports_workspace_switch(&context) {
        return Err(workspaces_unavailable());
    }
    let count = workspace_count(&context).ok_or_else(workspaces_unavailable)?;
    let from = current_workspace(&context, count).ok_or_else(workspaces_unavailable)?;
    let Some(to) = workspace_destination(selection, from, count) else {
        return Ok(action_denied("switch to a workspace that no longer exists"));
    };
    if to == from {
        return Ok(WindowOutcome::Applied);
    }
    send_client_message(
        &context,
        context.root,
        context.atoms.net_current_desktop,
        [to, x11rb::CURRENT_TIME, 0, 0, 0],
    )?;
    observe_request(
        "the window manager did not confirm the workspace switch",
        || current_workspace(&context, count) == Some(to),
    )
}

pub(crate) fn launcher_state(app_id: &str) -> Result<(bool, bool), WindowError> {
    let context = placement_context()?;
    let id = launcher_id(&context, app_id)?;
    let visible = ensure_window(&context, id, id.into())?.map_state == MapState::VIEWABLE;
    // EWMH activation can lag the input focus that a shortcut or the window
    // manager has already moved. Either observed route counts as focus.
    let active = read_active_window(&context) == Some(id) || input_focus_contains(&context, id);
    Ok((visible, visible && active))
}

fn input_focus_contains(context: &Context, id: Window) -> bool {
    let Ok(reply) = context.conn.get_input_focus() else {
        return false;
    };
    let Ok(reply) = reply.reply() else {
        return false;
    };
    let mut current = reply.focus;
    for _ in 0..16 {
        if current == id {
            return true;
        }
        if current == 0 || current == context.root {
            return false;
        }
        let Ok(tree) = context.conn.query_tree(current) else {
            return false;
        };
        let Ok(tree) = tree.reply() else {
            return false;
        };
        current = tree.parent;
    }
    false
}

pub(crate) fn launcher_follow_workspace(app_id: &str) -> Result<WindowOutcome, WindowError> {
    let context = placement_context()?;
    let atoms = &context.atoms;
    if !context.supports(atoms.net_wm_desktop) {
        return Ok(WindowOutcome::Applied);
    }
    let Some(current) =
        workspace_count(&context).and_then(|count| current_workspace(&context, count))
    else {
        return Ok(WindowOutcome::Applied);
    };
    let launcher = launcher_id(&context, app_id)?;
    match read_cardinal(&context, launcher, atoms.net_wm_desktop) {
        Some(desktop) if desktop != current && desktop != u32::MAX => {
            set_window_workspace(&context, launcher, current)
        }
        _ => Ok(WindowOutcome::Applied),
    }
}

fn launcher_id(context: &Context, app_id: &str) -> Result<Window, WindowError> {
    // GPUI 0.2.2's public X11 raw handle panics. It advertises both
    // properties itself; read back a unique match from the managed list.
    let mut candidates = read_client_list(context)?.into_iter().filter(|&id| {
        read_cardinal(context, id, context.atoms.net_wm_pid) == Some(std::process::id())
            && read_wm_class(context, id) == app_id
    });
    candidates
        .next()
        .filter(|_| candidates.next().is_none())
        .ok_or_else(|| WindowError::Platform {
            reason: "No unique managed X11 launcher matched this process".into(),
        })
}

fn capture_managed(
    context: &Context,
    id: Window,
) -> Result<Option<X11PlacementTarget>, WindowError> {
    let Some(pid) = read_cardinal(context, id, context.atoms.net_wm_pid)
        .filter(|pid| *pid != 0 && *pid != std::process::id())
    else {
        return Ok(None);
    };
    let class = read_wm_class(context, id);
    if class.is_empty() || !is_managed(context, id)? {
        return Ok(None);
    }
    let Some(process_start) = process_start(pid) else {
        return Ok(None);
    };
    Ok(Some(X11PlacementTarget {
        id,
        pid,
        process_start,
        class,
    }))
}

static HISTORY: std::sync::Mutex<DesktopHistory<X11PlacementTarget, X11State>> =
    std::sync::Mutex::new(DesktopHistory::new());

/// Probe EWMH capability before registering launcher commands.
pub fn x11_command_ids() -> Result<Vec<&'static str>, WindowError> {
    let context = placement_context()?;
    let mut commands = super::management::COMMANDS
        .iter()
        .chain(super::management::UNIX_COMMANDS)
        .filter(|definition| supports_operation(&context, definition.operation))
        .map(|definition| definition.id)
        .collect::<Vec<_>>();
    if supports_workspace_switch(&context) {
        commands.extend([
            "switch-workspace",
            "switch-next-workspace",
            "switch-previous-workspace",
        ]);
    }
    if supports_operation(&context, Operation::Workspace(0)) {
        commands.push("move-to-workspace");
    }
    Ok(commands)
}

fn supports_operation(context: &Context, operation: Operation) -> bool {
    use Operation::*;
    let atoms = &context.atoms;
    let state = |atom| context.supports(atoms.net_wm_state) && context.supports(atom);
    let geometry = context.supports(atoms.net_moveresize_window);
    match operation {
        Maximize | ToggleMaximize => {
            state(atoms.net_wm_state_maximized_vert) && state(atoms.net_wm_state_maximized_horz)
        }
        ToggleFullscreen => state(atoms.net_wm_state_fullscreen),
        ToggleTopmost => state(atoms.net_wm_state_above),
        Close => context.supports(atoms.net_close_window),
        WorkspaceStep(_) | Workspace(_) => {
            context.supports(atoms.net_wm_desktop)
                && context.supports(atoms.net_number_of_desktops)
                && workspace_count(context).is_some_and(|count| count > 1)
        }
        Minimize | Restore | Focus => true,
        Undo | DisplayStep(_) | Display(_) | Resize { .. } | Position { .. } | Preset { .. } => {
            geometry
        }
        TileOnDisplay { maximize, .. } => {
            geometry && (!maximize || supports_operation(context, Maximize))
        }
        other => geometry && other.is_basic_placement(),
    }
}

/// Apply a shared placement operation to a target captured before summon.
pub fn apply_x11_placement(
    target: &X11PlacementTarget,
    operation: Operation,
) -> Result<WindowOutcome, WindowError> {
    apply_x11_with_preferences(target, operation, Preferences::default())
}

pub fn apply_x11_with_preferences(
    target: &X11PlacementTarget,
    operation: Operation,
    preferences: Preferences,
) -> Result<WindowOutcome, WindowError> {
    let context = placement_context()?;
    if !supports_operation(&context, operation) {
        return Ok(WindowOutcome::Unsupported {
            reason: "the window manager does not advertise this operation".into(),
        });
    }
    let id = target.id;
    if capture_managed(&context, id)?.as_ref() != Some(target) {
        return Err(WindowError::NotFound { id: id.into() });
    }

    match operation {
        Operation::Focus => return focus(&context, id, id.into()),
        Operation::Minimize => return minimize(&context, id),
        Operation::Close => return close(&context, id),
        Operation::WorkspaceStep(step) => {
            return move_workspace(&context, id, X11WorkspaceSelection::Step(step))
        }
        Operation::Workspace(index) => {
            return move_workspace(&context, id, X11WorkspaceSelection::Index(index))
        }
        Operation::ToggleTopmost => {
            return toggle_atom(
                &context,
                id,
                context.atoms.net_wm_state_above,
                context.atoms.net_wm_action_above,
            )
        }
        _ => {}
    }
    let mut history = HISTORY.lock().map_err(|_| WindowError::Platform {
        reason: "X11 placement history is unavailable".into(),
    })?;
    let desktop = read_cardinal(&context, id, context.atoms.net_wm_desktop)
        .filter(|desktop| *desktop != u32::MAX);
    let areas = work_areas_for(&context, desktop);
    let prior = placement(&context, id, &areas)?;
    if operation == Operation::Undo {
        if let Some(original) = history.original(target, prior) {
            let result = restore_placement(&context, id, original, prior.work, &areas)?;
            if result == WindowOutcome::Applied {
                history.forget(target);
            }
            return Ok(result);
        }
        return Ok(WindowOutcome::Denied {
            reason: "no unchanged ANSA placement to undo".into(),
        });
    }
    let cycle = history.cycle(target, prior, operation);
    let result = match operation {
        Operation::Restore => restore(&context, id),
        Operation::Maximize => maximize(&context, id, true),
        Operation::ToggleMaximize => maximize(&context, id, prior.state != X11State::Maximized),
        Operation::ToggleFullscreen => toggle_atom(
            &context,
            id,
            context.atoms.net_wm_state_fullscreen,
            context.atoms.net_wm_action_fullscreen,
        ),
        operation => {
            if matches!(prior.state, X11State::Fullscreen | X11State::Minimized) {
                return Ok(WindowOutcome::Denied {
                    reason: "exit fullscreen or restore the minimized window first".into(),
                });
            }
            let mut layout = operation;
            let maximize_after = if let Operation::TileOnDisplay {
                region,
                work,
                maximize,
            } = operation
            {
                layout = Operation::TileOnDisplay {
                    region,
                    work,
                    maximize: false,
                };
                maximize
            } else {
                false
            };
            let Some(mut bounds) =
                desktop_bounds(layout, prior.frame, prior.work, &areas, preferences, cycle)
            else {
                return Ok(WindowOutcome::Denied {
                    reason: "no suitable destination display or layout is available".into(),
                });
            };
            let mut current = prior;
            if read_atoms(&context, id, context.atoms.net_wm_state)?
                .unwrap_or_default()
                .iter()
                .any(|atom| {
                    [
                        context.atoms.net_wm_state_maximized_vert,
                        context.atoms.net_wm_state_maximized_horz,
                    ]
                    .contains(atom)
                })
            {
                let outcome = maximize(&context, id, false)?;
                if outcome != WindowOutcome::Applied {
                    return Ok(outcome);
                }
                current = placement(&context, id, &areas)?;
                bounds = desktop_bounds(
                    layout,
                    current.frame,
                    current.work,
                    &areas,
                    preferences,
                    cycle,
                )
                .unwrap_or(bounds);
            }
            place(&context, id, current.frame, bounds).and_then(|outcome| {
                if maximize_after && outcome == WindowOutcome::Applied {
                    maximize(&context, id, true)
                } else {
                    Ok(outcome)
                }
            })
        }
    };
    if let Ok(after) = placement(&context, id, &areas) {
        history.record(target.clone(), prior, after, operation, cycle);
    }
    result
}

fn placement(
    context: &Context,
    window: Window,
    areas: &[WorkArea],
) -> Result<Placement<X11State>, WindowError> {
    let frame = read_bounds(context, window)?;
    let work = display_containing(frame, areas)
        .and_then(|index| areas.get(index))
        .copied()
        .or_else(|| areas.first().copied())
        .ok_or(WindowError::Unsupported {
            reason: "no display work area".into(),
        })?;
    Ok(Placement {
        frame,
        work,
        state: read_state(context, window)?,
    })
}

fn restore_placement(
    context: &Context,
    id: Window,
    original: Placement<X11State>,
    work: WorkArea,
    areas: &[WorkArea],
) -> Result<WindowOutcome, WindowError> {
    let outcome = restore(context, id)?;
    if outcome != WindowOutcome::Applied {
        return Ok(outcome);
    }
    let target = if areas.contains(&original.work) {
        original.frame
    } else {
        original.frame.clamped_to(work)
    };
    let outcome = place(context, id, read_bounds(context, id)?, target)?;
    if outcome != WindowOutcome::Applied {
        return Ok(outcome);
    }
    match original.state {
        X11State::Normal => Ok(outcome),
        X11State::Maximized => maximize(context, id, true),
        X11State::Fullscreen => toggle_atom(
            context,
            id,
            context.atoms.net_wm_state_fullscreen,
            context.atoms.net_wm_action_fullscreen,
        ),
        X11State::Minimized => minimize(context, id),
    }
}

fn placement_context() -> Result<Context, WindowError> {
    if is_wayland() {
        return Err(WindowError::Unsupported {
            reason: WAYLAND_REASON.into(),
        });
    }
    let context = connect()?;
    let atoms = &context.atoms;
    if ![atoms.net_client_list, atoms.net_active_window]
        .into_iter()
        .all(|atom| context.supports(atom))
    {
        return Err(WindowError::Unsupported {
            reason: "this X11 window manager does not report managed windows and active focus"
                .into(),
        });
    }
    Ok(context)
}

fn is_managed(context: &Context, id: Window) -> Result<bool, WindowError> {
    Ok(read_client_list(context)?.contains(&id)
        && !ensure_window(context, id, id.into())?.override_redirect
        && !window_type_is_ignored(context, id))
}

fn process_start(pid: u32) -> Option<u64> {
    let mut stat = Vec::new();
    std::fs::File::open(format!("/proc/{pid}/stat"))
        .ok()?
        .take(4096)
        .read_to_end(&mut stat)
        .ok()?;
    // comm is enclosed in parentheses and may itself contain spaces or ')'.
    let end = stat.iter().rposition(|byte| *byte == b')')?;
    let fields = std::str::from_utf8(stat.get(end + 1..)?).ok()?;
    fields.split_ascii_whitespace().nth(19)?.parse().ok()
}

struct Atoms {
    net_supported: u32,
    net_supporting_wm_check: u32,
    net_client_list: u32,
    net_active_window: u32,
    net_wm_name: u32,
    net_wm_state: u32,
    net_wm_state_hidden: u32,
    net_wm_state_maximized_vert: u32,
    net_wm_state_maximized_horz: u32,
    net_wm_state_fullscreen: u32,
    net_wm_state_above: u32,
    net_close_window: u32,
    net_moveresize_window: u32,
    net_frame_extents: u32,
    net_wm_allowed_actions: u32,
    net_wm_action_move: u32,
    net_wm_action_resize: u32,
    net_wm_action_minimize: u32,
    net_wm_action_maximize_vert: u32,
    net_wm_action_maximize_horz: u32,
    net_wm_action_fullscreen: u32,
    net_wm_action_above: u32,
    net_wm_action_close: u32,
    net_wm_action_change_desktop: u32,
    net_number_of_desktops: u32,
    net_desktop_names: u32,
    utf8_string: u32,
    net_wm_desktop: u32,
    net_current_desktop: u32,
    net_workarea: u32,
    net_wm_pid: u32,
    net_wm_window_type: u32,
    net_wm_window_type_desktop: u32,
    net_wm_window_type_dock: u32,
    wm_class: u32,
    wm_name: u32,
    wm_state: u32,
    wm_change_state: u32,
    wm_protocols: u32,
    wm_delete_window: u32,
}

struct Context {
    conn: RustConnection<DeadlineStream>,
    root: Window,
    atoms: Atoms,
    supported: Vec<u32>,
}

impl Context {
    fn supports(&self, atom: u32) -> bool {
        atom != 0 && self.supported.contains(&atom)
    }
}

pub(super) fn capabilities() -> WindowCapabilities {
    if is_wayland() {
        let integration = WindowCapability::IntegrationRequired {
            reason: WAYLAND_REASON.into(),
        };
        return WindowCapabilities {
            enumerate: integration.clone(),
            focus: integration.clone(),
            move_resize: integration.clone(),
            displays: integration,
        };
    }
    let context = match connect() {
        Ok(context) => context,
        Err(WindowError::Unsupported { reason }) => return WindowCapabilities::unsupported(reason),
        Err(error) => {
            let unavailable = WindowCapability::TemporarilyUnavailable {
                reason: error.reason(),
            };
            return WindowCapabilities {
                enumerate: unavailable.clone(),
                focus: unavailable.clone(),
                move_resize: unavailable.clone(),
                displays: unavailable,
            };
        }
    };
    let has_client_list = read_client_list(&context).is_ok();
    let has_work_areas = !work_areas(&context).is_empty();
    WindowCapabilities {
        enumerate: if has_client_list {
            WindowCapability::Available
        } else {
            WindowCapability::Unsupported {
                reason: "the X11 window manager does not expose _NET_CLIENT_LIST".to_owned(),
            }
        },
        focus: if context.supports(context.atoms.net_active_window) {
            WindowCapability::Degraded {
                reason: "X11 window managers may refuse focus requests".to_owned(),
            }
        } else {
            WindowCapability::Unsupported {
                reason: "the X11 window manager does not advertise focus requests".to_owned(),
            }
        },
        move_resize: if context.supports(context.atoms.net_moveresize_window) && has_work_areas {
            WindowCapability::Degraded {
                reason: "X11 window managers may adjust or deny placement requests".to_owned(),
            }
        } else {
            WindowCapability::Unsupported {
                reason: "X11 window-manager placement or display geometry is unavailable"
                    .to_owned(),
            }
        },
        displays: if has_work_areas {
            WindowCapability::Available
        } else {
            WindowCapability::Degraded {
                reason: "no RandR monitor or _NET_WORKAREA geometry is available".to_owned(),
            }
        },
    }
}

pub(super) fn list() -> Result<Vec<WindowInfo>, WindowError> {
    if is_wayland() {
        return Err(WindowError::Unsupported {
            reason: WAYLAND_REASON.to_owned(),
        });
    }
    let context = connect()?;
    let clients = read_client_list(&context)?;
    let active = read_active_window(&context).unwrap_or(0);
    let areas = work_areas(&context);
    let own_pid = std::process::id();

    let mut windows = Vec::with_capacity(clients.len().min(MAX_WINDOWS));
    for window in clients.into_iter().take(MAX_WINDOWS) {
        let attributes = context
            .conn
            .get_window_attributes(window)
            .map_err(|error| platform_error("X11 window attribute query failed", error))
            .and_then(|cookie| {
                cookie
                    .reply()
                    .map_err(|error| platform_error("X11 window attribute query failed", error))
            });
        let Ok(attributes) = attributes else {
            continue;
        };
        let Ok(state) = read_state(&context, window) else {
            continue;
        };
        if attributes.override_redirect
            || (attributes.map_state != MapState::VIEWABLE && state != X11State::Minimized)
        {
            continue;
        }
        if window_type_is_ignored(&context, window) {
            continue;
        }
        let pid = read_cardinal(&context, window, context.atoms.net_wm_pid).unwrap_or(0);
        if own_pid != 0 && pid == own_pid {
            continue;
        }
        let title = read_title(&context, window);
        if title.is_empty() {
            continue;
        }
        let Some(bounds) = read_bounds(&context, window).ok() else {
            continue;
        };
        if bounds.is_empty() {
            continue;
        }
        let app = read_wm_class(&context, window);
        let app = if app.is_empty() {
            "unknown".to_owned()
        } else {
            app
        };
        windows.push(WindowInfo::new(
            u64::from(window),
            title,
            app,
            pid,
            bounds,
            window == active,
            x11_pure::display_for_bounds(
                (bounds.x, bounds.y, bounds.width, bounds.height),
                &area_tuples(&areas),
            )
            .map(|index| index as u32),
            match state {
                X11State::Normal => WindowState::Normal,
                X11State::Minimized => WindowState::Minimized,
                X11State::Maximized => WindowState::Maximized,
                X11State::Fullscreen => WindowState::Fullscreen,
            },
        ));
    }

    windows.sort_by(|a, b| {
        (!a.focused, &a.app, &a.title, a.id).cmp(&(!b.focused, &b.app, &b.title, b.id))
    });
    Ok(windows)
}

pub(super) fn perform(id: u64, action: WindowAction) -> Result<WindowOutcome, WindowError> {
    if is_wayland() {
        return Ok(WindowOutcome::Unsupported {
            reason: WAYLAND_REASON.to_owned(),
        });
    }
    let window = u32::try_from(id).map_err(|_| WindowError::NotFound { id })?;
    let context = connect()?;
    if !read_client_list(&context)?.contains(&window) {
        return Err(WindowError::NotFound { id });
    }
    let attributes = ensure_window(&context, window, id)?;
    if attributes.override_redirect || window_type_is_ignored(&context, window) {
        return Err(WindowError::Invalid {
            reason: "the target is an override-redirect window".to_owned(),
        });
    }
    let pid = read_cardinal(&context, window, context.atoms.net_wm_pid).unwrap_or(0);
    if pid != 0 && pid == std::process::id() {
        return Err(WindowError::Invalid {
            reason: "the launcher's own window cannot be targeted".to_owned(),
        });
    }

    match action {
        WindowAction::Focus => focus(&context, window, id),
        WindowAction::Minimize => minimize(&context, window),
        WindowAction::Maximize => maximize(&context, window, true),
        WindowAction::Restore => restore(&context, window),
        WindowAction::Center
        | WindowAction::LeftHalf
        | WindowAction::RightHalf
        | WindowAction::TopHalf
        | WindowAction::BottomHalf
        | WindowAction::NextDisplay
        | WindowAction::PreviousDisplay => geometry(&context, window, action),
    }
}

fn minimize(context: &Context, window: Window) -> Result<WindowOutcome, WindowError> {
    if read_state(context, window)? == X11State::Minimized {
        return Ok(WindowOutcome::Applied);
    }
    if !allows_action(context, window, context.atoms.net_wm_action_minimize) {
        return Ok(action_denied("minimize"));
    }
    // ICCCM WM_CHANGE_STATE / IconicState. EWMH HIDDEN is read-only.
    send_client_message(
        context,
        window,
        context.atoms.wm_change_state,
        [3, 0, 0, 0, 0],
    )?;
    verify_state(context, window.into(), X11State::Minimized)
}

fn restore(context: &Context, window: Window) -> Result<WindowOutcome, WindowError> {
    if read_state(context, window)? == X11State::Minimized {
        let outcome = focus(context, window, window.into())?;
        if outcome != WindowOutcome::Applied {
            return Ok(outcome);
        }
    }
    let atoms = &context.atoms;
    let state = read_atoms(context, window, atoms.net_wm_state)?.unwrap_or_default();
    if state.contains(&atoms.net_wm_state_fullscreen) {
        request_state(context, window, atoms.net_wm_state_fullscreen, 0, false)?;
    }
    if state.contains(&atoms.net_wm_state_maximized_vert)
        || state.contains(&atoms.net_wm_state_maximized_horz)
    {
        request_state(
            context,
            window,
            atoms.net_wm_state_maximized_vert,
            atoms.net_wm_state_maximized_horz,
            false,
        )?;
    }
    verify_state(context, window.into(), X11State::Normal)
}

fn maximize(context: &Context, window: Window, add: bool) -> Result<WindowOutcome, WindowError> {
    let atoms = &context.atoms;
    let expected = if add {
        X11State::Maximized
    } else {
        X11State::Normal
    };
    let state = read_state(context, window)?;
    if matches!(state, X11State::Minimized | X11State::Fullscreen) {
        return Ok(action_denied(
            "change maximization while the window is minimized or fullscreen",
        ));
    }
    if add
        && (!allows_action(context, window, atoms.net_wm_action_maximize_vert)
            || !allows_action(context, window, atoms.net_wm_action_maximize_horz))
    {
        return Ok(action_denied("maximize"));
    }
    request_state(
        context,
        window,
        atoms.net_wm_state_maximized_vert,
        atoms.net_wm_state_maximized_horz,
        add,
    )?;
    verify_state(context, window.into(), expected)
}

fn toggle_atom(
    context: &Context,
    window: Window,
    atom: Atom,
    action: Atom,
) -> Result<WindowOutcome, WindowError> {
    if read_state(context, window)? == X11State::Minimized
        || !allows_action(context, window, action)
    {
        return Ok(action_denied("change the requested state"));
    }
    let added = !read_atoms(context, window, context.atoms.net_wm_state)?
        .unwrap_or_default()
        .contains(&atom);
    request_state(context, window, atom, 0, added)?;
    observe_request(
        "the window manager did not confirm the requested state",
        || {
            read_atoms(context, window, context.atoms.net_wm_state)
                .ok()
                .is_some_and(|state| state.unwrap_or_default().contains(&atom) == added)
        },
    )
}

fn close(context: &Context, window: Window) -> Result<WindowOutcome, WindowError> {
    use x11rb::errors::ReplyError;
    use x11rb::protocol::ErrorKind;
    // Do not ask a WM to force-close a client that lacks WM_DELETE_WINDOW.
    let atoms = &context.atoms;
    if !allows_action(context, window, atoms.net_wm_action_close)
        || !read_atoms(context, window, atoms.wm_protocols)?
            .unwrap_or_default()
            .contains(&atoms.wm_delete_window)
    {
        return Ok(action_denied("close the window cooperatively"));
    }
    send_client_message(context, window, atoms.net_close_window, [0, 2, 0, 0, 0])?;
    observe_request(
        "a close was requested; the app may be waiting for confirmation",
        || {
            context.conn.get_window_attributes(window).ok().is_some_and(|request|
            matches!(request.reply(), Err(ReplyError::X11Error(error)) if error.error_kind == ErrorKind::Window))
        },
    )
}

fn observe_request(
    reason: &str,
    mut applied: impl FnMut() -> bool,
) -> Result<WindowOutcome, WindowError> {
    for attempt in 0..=RETRIES {
        if attempt != 0 {
            std::thread::sleep(RETRY_DELAY);
        }
        if applied() {
            return Ok(WindowOutcome::Applied);
        }
    }
    Ok(WindowOutcome::Unverified {
        reason: reason.into(),
    })
}

fn action_denied(action: &str) -> WindowOutcome {
    WindowOutcome::Denied {
        reason: format!("the window manager did not allow ANSA to {action}"),
    }
}

fn workspace_count(context: &Context) -> Option<u32> {
    read_cardinal(context, context.root, context.atoms.net_number_of_desktops)
        .filter(|count| (1..=MAX_WORKSPACES).contains(count))
}

fn current_workspace(context: &Context, count: u32) -> Option<u32> {
    read_cardinal(context, context.root, context.atoms.net_current_desktop)
        .filter(|index| *index < count)
}

fn supports_workspace_switch(context: &Context) -> bool {
    context.supports(context.atoms.net_current_desktop)
        && context.supports(context.atoms.net_number_of_desktops)
        && workspace_count(context)
            .filter(|count| *count > 1)
            .and_then(|count| current_workspace(context, count))
            .is_some()
}

fn workspaces_unavailable() -> WindowError {
    WindowError::Unsupported {
        reason: "the X11 window manager does not report usable workspaces".into(),
    }
}

fn workspace_destination(selection: X11WorkspaceSelection, from: u32, count: u32) -> Option<u32> {
    match selection {
        X11WorkspaceSelection::Index(index) => (index < count).then_some(index),
        X11WorkspaceSelection::Step(step) => {
            Some((i64::from(from) + i64::from(step)).rem_euclid(i64::from(count)) as u32)
        }
    }
}

fn move_workspace(
    context: &Context,
    window: Window,
    selection: X11WorkspaceSelection,
) -> Result<WindowOutcome, WindowError> {
    let atoms = &context.atoms;
    if !allows_action(context, window, atoms.net_wm_action_change_desktop) {
        return Ok(action_denied("move the window to another workspace"));
    }
    let Some(count) = workspace_count(context).filter(|count| *count > 1) else {
        return Ok(action_denied("find more than one workspace"));
    };
    let Some(from) =
        read_cardinal(context, window, atoms.net_wm_desktop).filter(|desktop| *desktop < count)
    else {
        return Ok(action_denied(
            "move a pinned window or one with no reported workspace",
        ));
    };
    let Some(to) = workspace_destination(selection, from, count) else {
        return Ok(action_denied(
            "move the window to a workspace that no longer exists",
        ));
    };
    if to == from {
        return Ok(WindowOutcome::Applied);
    }
    set_window_workspace(context, window, to)
}

fn set_window_workspace(
    context: &Context,
    window: Window,
    to: u32,
) -> Result<WindowOutcome, WindowError> {
    let desktop = context.atoms.net_wm_desktop;
    send_client_message(context, window, desktop, [to, 2, 0, 0, 0])?;
    observe_request(
        "the window manager did not confirm the workspace move",
        || read_cardinal(context, window, desktop) == Some(to),
    )
}

fn geometry(
    context: &Context,
    window: Window,
    action: WindowAction,
) -> Result<WindowOutcome, WindowError> {
    let bounds = read_bounds(context, window)?;
    let areas = work_areas(context);
    if areas.is_empty() {
        return Ok(WindowOutcome::Unverified {
            reason: "no X11 work area or RandR monitor geometry is available".to_owned(),
        });
    }
    let current = display_containing(bounds, &areas).unwrap_or(0);
    let selected = match action {
        WindowAction::NextDisplay => next_display(&areas, Some(current)).unwrap_or(current),
        WindowAction::PreviousDisplay => previous_display(&areas, Some(current)).unwrap_or(current),
        _ => current,
    };
    let work = areas[selected];
    let target = match action {
        WindowAction::Center => snap_center(work, bounds.width, bounds.height).clamped_to(work),
        WindowAction::LeftHalf => snap_left(work).clamped_to(work),
        WindowAction::RightHalf => snap_right(work).clamped_to(work),
        WindowAction::TopHalf => snap_top(work).clamped_to(work),
        WindowAction::BottomHalf => snap_bottom(work).clamped_to(work),
        WindowAction::NextDisplay | WindowAction::PreviousDisplay => {
            fill_work(work).clamped_to(work)
        }
        _ => unreachable!("geometry only handles placement actions"),
    };
    place(context, window, bounds, target)
}

fn place(
    context: &Context,
    window: Window,
    before: WindowBounds,
    target: WindowBounds,
) -> Result<WindowOutcome, WindowError> {
    if !context.supports(context.atoms.net_moveresize_window) {
        return Ok(WindowOutcome::Unsupported {
            reason: "the X11 window manager does not advertise _NET_MOVERESIZE_WINDOW".to_owned(),
        });
    }
    let moved = before.x != target.x || before.y != target.y;
    let resized = before.width != target.width || before.height != target.height;
    if !moved && !resized {
        return Ok(WindowOutcome::Applied);
    }
    if (moved && !allows_action(context, window, context.atoms.net_wm_action_move))
        || (resized && !allows_action(context, window, context.atoms.net_wm_action_resize))
    {
        return Ok(WindowOutcome::Denied {
            reason: "the window manager disallows the requested move or resize".into(),
        });
    }
    let frame = frame_extents(context, window);
    let Some(client) = frame.client_from_outer(target) else {
        return Ok(WindowOutcome::Denied {
            reason: "the layout is smaller than the window decorations".into(),
        });
    };
    let flags = STATIC_GRAVITY
        | if moved { 0b0011 << 8 } else { 0 }
        | if resized { 0b1100 << 8 } else { 0 }
        | (2 << 12);
    send_client_message(
        context,
        window,
        context.atoms.net_moveresize_window,
        [
            flags,
            client.x as u32,
            client.y as u32,
            client.width,
            client.height,
        ],
    )?;

    let mut observed = None;
    for attempt in 0..=RETRIES {
        if attempt > 0 {
            std::thread::sleep(RETRY_DELAY);
        }
        if let Ok(actual) = read_bounds(context, window) {
            observed = Some(actual);
            if bounds_close(actual, target) {
                return Ok(WindowOutcome::Applied);
            }
        }
    }

    Ok(WindowOutcome::Unverified {
        reason: match observed {
            Some(actual) => format!(
                "the X11 window manager adjusted the requested geometry to {}x{} at {},{}",
                actual.width, actual.height, actual.x, actual.y
            ),
            None => "the window geometry could not be read back after the request".to_owned(),
        },
    })
}

fn focus(context: &Context, window: Window, id: u64) -> Result<WindowOutcome, WindowError> {
    if !context.supports(context.atoms.net_active_window) {
        return Ok(WindowOutcome::Unsupported {
            reason: "the X11 window manager does not advertise _NET_ACTIVE_WINDOW".to_owned(),
        });
    }
    // source indication 2 = pager/direct user request; timestamp 0 lets the
    // window manager apply its normal focus-stealing policy.
    send_client_message(
        context,
        window,
        context.atoms.net_active_window,
        [2, 0, 0, 0, 0],
    )?;

    for attempt in 0..=RETRIES {
        if attempt > 0 {
            std::thread::sleep(RETRY_DELAY);
        }
        if read_active_window(context) == Some(window) {
            return Ok(WindowOutcome::Applied);
        }
    }
    Ok(WindowOutcome::Unverified {
        reason: format!(
            "the window manager did not change _NET_ACTIVE_WINDOW to the requested window ({id})"
        ),
    })
}

fn verify_state(
    context: &Context,
    id: u64,
    expected: X11State,
) -> Result<WindowOutcome, WindowError> {
    let window = u32::try_from(id).map_err(|_| WindowError::NotFound { id })?;
    for attempt in 0..=RETRIES {
        if attempt > 0 {
            std::thread::sleep(RETRY_DELAY);
        }
        if read_state(context, window).is_ok_and(|state| state == expected) {
            if expected != X11State::Normal {
                return Ok(WindowOutcome::Applied);
            }
            let atoms = &context.atoms;
            if read_atoms(context, window, atoms.net_wm_state).is_ok_and(|state| {
                let state = state.unwrap_or_default();
                !state.contains(&atoms.net_wm_state_maximized_vert)
                    && !state.contains(&atoms.net_wm_state_maximized_horz)
            }) {
                return Ok(WindowOutcome::Applied);
            }
        }
    }
    Ok(WindowOutcome::Unverified {
        reason: format!(
            "the observed _NET_WM_STATE is not {} after the request",
            state_label(expected)
        ),
    })
}

fn state_label(state: X11State) -> &'static str {
    match state {
        X11State::Normal => "normal",
        X11State::Minimized => "minimized",
        X11State::Maximized => "maximized",
        X11State::Fullscreen => "fullscreen",
    }
}

fn request_state(
    context: &Context,
    window: Window,
    first: u32,
    second: u32,
    add: bool,
) -> Result<(), WindowError> {
    if !context.supports(context.atoms.net_wm_state)
        || !context.supports(first)
        || (second != 0 && !context.supports(second))
    {
        return Err(WindowError::Unsupported {
            reason: "the X11 window manager does not advertise the requested _NET_WM_STATE atom"
                .to_owned(),
        });
    }
    let action = if add { 1 } else { 0 };
    send_client_message(
        context,
        window,
        context.atoms.net_wm_state,
        [action, first, second, 2, 0],
    )
}

fn send_client_message(
    context: &Context,
    target: Window,
    atom: u32,
    data: [u32; 5],
) -> Result<(), WindowError> {
    // The message destination is the root window; `ClientMessageEvent.window`
    // identifies the window the request applies to.
    let event = ClientMessageEvent::new(32, target, atom, data);
    context
        .conn
        .send_event(
            false,
            context.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )
        .map_err(|error| platform_error("X11 window-manager request failed", error))?
        .check()
        .map_err(|error| platform_error("X11 window-manager request failed", error))?;
    context
        .conn
        .flush()
        .map_err(|error| platform_error("X11 connection flush failed", error))
}

fn ensure_window(
    context: &Context,
    window: Window,
    id: u64,
) -> Result<x11rb::protocol::xproto::GetWindowAttributesReply, WindowError> {
    match context
        .conn
        .get_window_attributes(window)
        .map_err(|error| platform_error("X11 window attribute query failed", error))
        .and_then(|cookie| {
            cookie
                .reply()
                .map_err(|error| platform_error("X11 window attribute query failed", error))
        }) {
        Ok(attributes) => Ok(attributes),
        Err(_) => Err(WindowError::NotFound { id }),
    }
}

fn read_client_list(context: &Context) -> Result<Vec<Window>, WindowError> {
    read_values(
        context,
        context.root,
        context.atoms.net_client_list,
        AtomEnum::WINDOW,
    )?
    .ok_or_else(|| WindowError::Unsupported {
        reason: "the X11 window manager does not expose _NET_CLIENT_LIST".to_owned(),
    })
}

fn read_active_window(context: &Context) -> Option<Window> {
    read_values(
        context,
        context.root,
        context.atoms.net_active_window,
        AtomEnum::WINDOW,
    )
    .ok()
    .flatten()
    .and_then(|values| values.first().copied())
}

fn read_cardinal(context: &Context, window: Window, atom: u32) -> Option<u32> {
    if atom == 0 {
        return None;
    }
    read_values(context, window, atom, AtomEnum::CARDINAL)
        .ok()
        .flatten()
        .and_then(|values| values.first().copied())
}

fn read_title(context: &Context, window: Window) -> String {
    if context.atoms.net_wm_name != 0 {
        if let Ok(Some(bytes)) = get_property(context, window, context.atoms.net_wm_name) {
            let title = x11_pure::parse_title(&bytes);
            if !title.is_empty() {
                return title;
            }
        }
    }
    if context.atoms.wm_name != 0 {
        if let Ok(Some(bytes)) = get_property(context, window, context.atoms.wm_name) {
            return x11_pure::parse_title(&bytes);
        }
    }
    String::new()
}

fn read_wm_class(context: &Context, window: Window) -> String {
    if context.atoms.wm_class == 0 {
        return String::new();
    }
    get_property(context, window, context.atoms.wm_class)
        .ok()
        .flatten()
        .map(|bytes| x11_pure::parse_wm_class(&bytes))
        .unwrap_or_default()
}

fn read_state(context: &Context, window: Window) -> Result<X11State, WindowError> {
    let state = get_typed_property(
        context,
        window,
        context.atoms.wm_state,
        context.atoms.wm_state,
        32,
    )?;
    const ICONIC: u32 = 3;
    if state.is_some_and(|bytes| x11_pure::parse_u32_array(&bytes).first() == Some(&ICONIC)) {
        return Ok(X11State::Minimized);
    }
    let atoms = read_atoms(context, window, context.atoms.net_wm_state)?.unwrap_or_default();
    Ok(x11_pure::state_from_atoms(
        &atoms,
        context.atoms.net_wm_state_hidden,
        context.atoms.net_wm_state_maximized_vert,
        context.atoms.net_wm_state_maximized_horz,
        context.atoms.net_wm_state_fullscreen,
    ))
}

fn read_bounds(context: &Context, window: Window) -> Result<WindowBounds, WindowError> {
    let geometry = context
        .conn
        .get_geometry(window)
        .map_err(|error| platform_error("X11 window geometry query failed", error))?
        .reply()
        .map_err(|error| platform_error("X11 window geometry query failed", error))?;
    let translated = context
        .conn
        .translate_coordinates(window, context.root, 0, 0)
        .map_err(|error| platform_error("X11 window position query failed", error))?
        .reply()
        .map_err(|error| platform_error("X11 window position query failed", error))?;
    Ok(
        frame_extents(context, window).outer_from_client(WindowBounds::new(
            i32::from(translated.dst_x),
            i32::from(translated.dst_y),
            u32::from(geometry.width),
            u32::from(geometry.height),
        )),
    )
}

fn frame_extents(context: &Context, window: Window) -> FrameExtents {
    read_values(
        context,
        window,
        context.atoms.net_frame_extents,
        AtomEnum::CARDINAL,
    )
    .ok()
    .flatten()
    .and_then(|values| FrameExtents::from_values(&values))
    .unwrap_or_default()
}

fn allows_action(context: &Context, window: Window, action: u32) -> bool {
    match read_atoms(context, window, context.atoms.net_wm_allowed_actions) {
        Ok(Some(actions)) => action != 0 && actions.contains(&action),
        Ok(None) => true, // An absent optional property does not deny the action.
        Err(_) => false,
    }
}

fn read_atoms(
    context: &Context,
    window: Window,
    property: Atom,
) -> Result<Option<Vec<u32>>, WindowError> {
    read_values(context, window, property, AtomEnum::ATOM)
}

fn read_values(
    context: &Context,
    window: Window,
    property: Atom,
    kind: AtomEnum,
) -> Result<Option<Vec<u32>>, WindowError> {
    Ok(
        get_typed_property(context, window, property, kind.into(), 32)?
            .map(|bytes| x11_pure::parse_u32_array(&bytes)),
    )
}

fn window_type_is_ignored(context: &Context, window: Window) -> bool {
    if context.atoms.net_wm_window_type == 0 {
        return false;
    }
    let Ok(Some(types)) = read_atoms(context, window, context.atoms.net_wm_window_type) else {
        return false;
    };
    types.contains(&context.atoms.net_wm_window_type_desktop)
        || types.contains(&context.atoms.net_wm_window_type_dock)
}

fn get_property(
    context: &Context,
    window: Window,
    property: u32,
) -> Result<Option<Vec<u8>>, WindowError> {
    get_typed_property(context, window, property, AtomEnum::ANY.into(), 8)
}

fn get_typed_property(
    context: &Context,
    window: Window,
    property: Atom,
    kind: Atom,
    width: u8,
) -> Result<Option<Vec<u8>>, WindowError> {
    if property == 0 {
        return Ok(None);
    }
    let reply = context
        .conn
        .get_property(false, window, property, kind, 0, MAX_PROPERTY_LONGS)
        .map_err(|error| platform_error("X11 property query failed", error))?
        .reply()
        .map_err(|error| platform_error("X11 property query failed", error))?;
    if reply.format == 0 {
        return Ok(None);
    }
    if reply.format != width || reply.bytes_after != 0 || (kind != 0 && reply.type_ != kind) {
        return Err(WindowError::Platform {
            reason: "X11 window property has unexpected type or length".into(),
        });
    }
    Ok(Some(reply.value))
}

fn work_areas(context: &Context) -> Vec<WorkArea> {
    work_areas_for(context, None)
}

fn work_areas_for(context: &Context, desktop: Option<u32>) -> Vec<WorkArea> {
    let mut areas = randr_areas(context);
    let desktop = net_work_area(context, desktop);
    if let Some(desktop) = desktop {
        if areas.is_empty() {
            areas.push(desktop);
        } else {
            for area in &mut areas {
                if let Some(usable) = intersect(*area, desktop) {
                    *area = usable;
                }
            }
        }
    }
    areas.sort_by_key(|area| (area.x, area.y, area.width, area.height));
    areas
}

fn randr_areas(context: &Context) -> Vec<WorkArea> {
    let Ok(reply) = context
        .conn
        .randr_get_monitors(context.root, true)
        .map_err(|error| platform_error("X11 RandR monitor query failed", error))
        .and_then(|cookie| {
            cookie
                .reply()
                .map_err(|error| platform_error("X11 RandR monitor query failed", error))
        })
    else {
        return Vec::new();
    };
    reply
        .monitors
        .into_iter()
        .filter(|monitor| monitor.width > 0 && monitor.height > 0)
        .map(|monitor| {
            WorkArea::new(
                i32::from(monitor.x),
                i32::from(monitor.y),
                u32::from(monitor.width),
                u32::from(monitor.height),
            )
        })
        .collect()
}

fn intersect(area: WorkArea, desktop: WorkArea) -> Option<WorkArea> {
    let left = i64::from(area.x.max(desktop.x));
    let top = i64::from(area.y.max(desktop.y));
    let right = (i64::from(area.x) + i64::from(area.width))
        .min(i64::from(desktop.x) + i64::from(desktop.width));
    let bottom = (i64::from(area.y) + i64::from(area.height))
        .min(i64::from(desktop.y) + i64::from(desktop.height));
    (right > left && bottom > top).then(|| {
        WorkArea::new(
            left as i32,
            top as i32,
            (right - left) as u32,
            (bottom - top) as u32,
        )
    })
}

fn net_work_area(context: &Context, desktop: Option<u32>) -> Option<WorkArea> {
    let desktop = desktop
        .or_else(|| read_cardinal(context, context.root, context.atoms.net_current_desktop))
        .unwrap_or(0);
    let values = read_values(
        context,
        context.root,
        context.atoms.net_workarea,
        AtomEnum::CARDINAL,
    )
    .ok()??;
    x11_pure::work_area(&values, desktop)
        .map(|(x, y, width, height)| WorkArea::new(x, y, width, height))
}

fn area_tuples(areas: &[WorkArea]) -> Vec<(i32, i32, u32, u32)> {
    areas
        .iter()
        .map(|area| (area.x, area.y, area.width, area.height))
        .collect()
}

fn bounds_close(actual: WindowBounds, requested: WindowBounds) -> bool {
    actual.x.abs_diff(requested.x) <= GEOMETRY_TOLERANCE as u32
        && actual.y.abs_diff(requested.y) <= GEOMETRY_TOLERANCE as u32
        && actual.width.abs_diff(requested.width) <= GEOMETRY_TOLERANCE as u32
        && actual.height.abs_diff(requested.height) <= GEOMETRY_TOLERANCE as u32
}

fn platform_error(label: &str, error: impl std::fmt::Display) -> WindowError {
    WindowError::Platform {
        reason: format!("{label}: {error}"),
    }
}

fn connect() -> Result<Context, WindowError> {
    if std::env::var_os("DISPLAY")
        .filter(|display| !display.is_empty())
        .is_none()
    {
        return Err(WindowError::Unsupported {
            reason: "DISPLAY is not set; no X11 display is available".to_owned(),
        });
    }
    let (conn, screen) = x11_transport::connect(Instant::now() + X11_TIMEOUT)
        .map_err(|error| platform_error("cannot connect to the X11 display", error))?;
    let root = conn.setup().roots[screen].root;
    let intern = |name: &str| -> Result<u32, WindowError> {
        conn.intern_atom(false, name.as_bytes())
            .map_err(|error| platform_error("X11 atom query failed", error))?
            .reply()
            .map(|reply| reply.atom)
            .map_err(|error| platform_error("X11 atom query failed", error))
    };
    let atoms = Atoms {
        net_supported: intern("_NET_SUPPORTED")?,
        net_supporting_wm_check: intern("_NET_SUPPORTING_WM_CHECK")?,
        net_client_list: intern("_NET_CLIENT_LIST")?,
        net_active_window: intern("_NET_ACTIVE_WINDOW")?,
        net_wm_name: intern("_NET_WM_NAME")?,
        net_wm_state: intern("_NET_WM_STATE")?,
        net_wm_state_hidden: intern("_NET_WM_STATE_HIDDEN")?,
        net_wm_state_maximized_vert: intern("_NET_WM_STATE_MAXIMIZED_VERT")?,
        net_wm_state_maximized_horz: intern("_NET_WM_STATE_MAXIMIZED_HORZ")?,
        net_wm_state_fullscreen: intern("_NET_WM_STATE_FULLSCREEN")?,
        net_wm_state_above: intern("_NET_WM_STATE_ABOVE")?,
        net_close_window: intern("_NET_CLOSE_WINDOW")?,
        net_moveresize_window: intern("_NET_MOVERESIZE_WINDOW")?,
        net_frame_extents: intern("_NET_FRAME_EXTENTS")?,
        net_wm_allowed_actions: intern("_NET_WM_ALLOWED_ACTIONS")?,
        net_wm_action_move: intern("_NET_WM_ACTION_MOVE")?,
        net_wm_action_resize: intern("_NET_WM_ACTION_RESIZE")?,
        net_wm_action_minimize: intern("_NET_WM_ACTION_MINIMIZE")?,
        net_wm_action_maximize_vert: intern("_NET_WM_ACTION_MAXIMIZE_VERT")?,
        net_wm_action_maximize_horz: intern("_NET_WM_ACTION_MAXIMIZE_HORZ")?,
        net_wm_action_fullscreen: intern("_NET_WM_ACTION_FULLSCREEN")?,
        net_wm_action_above: intern("_NET_WM_ACTION_ABOVE")?,
        net_wm_action_close: intern("_NET_WM_ACTION_CLOSE")?,
        net_wm_action_change_desktop: intern("_NET_WM_ACTION_CHANGE_DESKTOP")?,
        net_number_of_desktops: intern("_NET_NUMBER_OF_DESKTOPS")?,
        net_desktop_names: intern("_NET_DESKTOP_NAMES")?,
        utf8_string: intern("UTF8_STRING")?,
        net_wm_desktop: intern("_NET_WM_DESKTOP")?,
        net_current_desktop: intern("_NET_CURRENT_DESKTOP")?,
        net_workarea: intern("_NET_WORKAREA")?,
        net_wm_pid: intern("_NET_WM_PID")?,
        net_wm_window_type: intern("_NET_WM_WINDOW_TYPE")?,
        net_wm_window_type_desktop: intern("_NET_WM_WINDOW_TYPE_DESKTOP")?,
        net_wm_window_type_dock: intern("_NET_WM_WINDOW_TYPE_DOCK")?,
        wm_class: intern("WM_CLASS")?,
        wm_name: intern("WM_NAME")?,
        wm_state: intern("WM_STATE")?,
        wm_change_state: intern("WM_CHANGE_STATE")?,
        wm_protocols: intern("WM_PROTOCOLS")?,
        wm_delete_window: intern("WM_DELETE_WINDOW")?,
    };
    let mut context = Context {
        conn,
        root,
        atoms,
        supported: Vec::new(),
    };
    let check = context.atoms.net_supporting_wm_check;
    let read_check = |window| -> Option<Window> {
        let windows = read_values(&context, window, check, AtomEnum::WINDOW).ok()??;
        match windows.as_slice() {
            [id] if *id != 0 && *id != root => Some(*id),
            _ => None,
        }
    };
    if read_check(root).is_some_and(|wm| read_check(wm) == Some(wm)) {
        context.supported =
            read_atoms(&context, root, context.atoms.net_supported)?.unwrap_or_default();
    }
    Ok(context)
}

pub(super) fn is_wayland() -> bool {
    // An exported-but-empty variable is not a session. Only a non-empty socket
    // or display name means the process is attached to Wayland.
    std::env::var_os("WAYLAND_SOCKET").is_some_and(|value| !value.is_empty())
        || super::linux_session_is_wayland(
            std::env::var("XDG_SESSION_TYPE").ok().as_deref(),
            std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
        )
}

const WAYLAND_REASON: &str =
    "Wayland does not expose window enumeration or placement to applications; Ansa does not fall back to X11 under Wayland";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_reason_is_actionable() {
        assert!(!WAYLAND_REASON.is_empty());
        assert!(WAYLAND_REASON.contains("Wayland"));
    }

    #[test]
    fn bounds_tolerance_is_symmetric() {
        let requested = WindowBounds::new(10, 20, 800, 600);
        assert!(bounds_close(requested, requested));
        assert!(bounds_close(WindowBounds::new(18, 28, 792, 608), requested));
        assert!(!bounds_close(
            WindowBounds::new(19, 20, 800, 600),
            requested
        ));
    }

    #[test]
    fn area_tuples_preserve_order() {
        let areas = [
            WorkArea::new(-1920, 0, 1920, 1080),
            WorkArea::new(0, 0, 1920, 1080),
        ];
        assert_eq!(
            area_tuples(&areas),
            vec![(-1920, 0, 1920, 1080), (0, 0, 1920, 1080)]
        );
    }
}
