//! X11 implementation of the window contract using EWMH and RandR.
//!
//! Every request is a message to the window manager, not a guarantee. Focus,
//! state and geometry are read back after each request; a request without an
//! observed result is [`WindowOutcome::Unverified`].
//!
//! Wayland is rejected before any connection is opened. An XWayland `DISPLAY`
//! is not an X11 session, and this module never falls back to X11 when
//! `WAYLAND_DISPLAY` or a Wayland `XDG_SESSION_TYPE` is present.

use std::time::Duration;

use x11rb::connection::Connection;
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xproto::{
    AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask, MapState, Window,
};
use x11rb::rust_connection::RustConnection;

use super::x11_pure::{self, X11State};
use super::{
    display_containing, fill_work, next_display, previous_display, snap_bottom, snap_center,
    snap_left, snap_right, snap_top, WindowAction, WindowBounds, WindowCapabilities,
    WindowCapability, WindowError, WindowInfo, WindowOutcome, WindowState, WorkArea,
};

const MAX_PROPERTY_LONGS: u32 = 4096;
const MAX_WINDOWS: usize = 4096;
const RETRIES: usize = 8;
const RETRY_DELAY: Duration = Duration::from_millis(15);
/// Client geometry is confirmed within this many pixels. Frame decorations and
/// rounding can shift a client window by a few pixels.
const GEOMETRY_TOLERANCE: i32 = 8;
const STATIC_GRAVITY: u32 = 10;

struct Atoms {
    net_client_list: u32,
    net_active_window: u32,
    net_wm_name: u32,
    net_wm_state: u32,
    net_wm_state_hidden: u32,
    net_wm_state_maximized_vert: u32,
    net_wm_state_maximized_horz: u32,
    net_wm_state_fullscreen: u32,
    net_moveresize_window: u32,
    net_current_desktop: u32,
    net_workarea: u32,
    net_wm_pid: u32,
    net_wm_window_type: u32,
    net_wm_window_type_desktop: u32,
    net_wm_window_type_dock: u32,
    wm_class: u32,
    wm_name: u32,
}

struct Context {
    conn: RustConnection,
    root: Window,
    atoms: Atoms,
}

pub(super) fn capabilities() -> WindowCapabilities {
    if is_wayland() {
        return WindowCapabilities::unsupported(WAYLAND_REASON);
    }
    let context = match connect() {
        Ok(context) => context,
        Err(error) => return WindowCapabilities::unsupported(error.reason()),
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
        focus: WindowCapability::Degraded {
            reason: "X11 window managers may refuse _NET_ACTIVE_WINDOW; activation is verified after the request".to_owned(),
        },
        move_resize: WindowCapability::Degraded {
            reason: "X11 window managers may ignore or adjust placement requests; geometry is verified after the request".to_owned(),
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
        if attributes.override_redirect || attributes.map_state != MapState::VIEWABLE {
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
        let state = read_state(&context, window);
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

    windows.sort_by(|a, b| (&a.app, &a.title, a.id).cmp(&(&b.app, &b.title, b.id)));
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
    let attributes = ensure_window(&context, window, id)?;
    if attributes.override_redirect {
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
        WindowAction::Minimize => {
            request_state(&context, window, context.atoms.net_wm_state_hidden, 0, true)?;
            verify_state(&context, id, X11State::Minimized)
        }
        WindowAction::Maximize => {
            request_state(
                &context,
                window,
                context.atoms.net_wm_state_maximized_vert,
                context.atoms.net_wm_state_maximized_horz,
                true,
            )?;
            verify_state(&context, id, X11State::Maximized)
        }
        WindowAction::Restore => {
            request_state(
                &context,
                window,
                context.atoms.net_wm_state_maximized_vert,
                context.atoms.net_wm_state_maximized_horz,
                false,
            )?;
            request_state(
                &context,
                window,
                context.atoms.net_wm_state_fullscreen,
                0,
                false,
            )?;
            request_state(
                &context,
                window,
                context.atoms.net_wm_state_hidden,
                0,
                false,
            )?;
            verify_state(&context, id, X11State::Normal)
        }
        WindowAction::Center
        | WindowAction::LeftHalf
        | WindowAction::RightHalf
        | WindowAction::TopHalf
        | WindowAction::BottomHalf
        | WindowAction::NextDisplay
        | WindowAction::PreviousDisplay => geometry(&context, window, action),
    }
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
    if context.atoms.net_moveresize_window == 0 {
        return Ok(WindowOutcome::Unsupported {
            reason: "the X11 window manager does not advertise _NET_MOVERESIZE_WINDOW".to_owned(),
        });
    }

    let flags = STATIC_GRAVITY
        | (1 << 8)  // x present
        | (1 << 9)  // y present
        | (1 << 10) // width present
        | (1 << 11) // height present
        | (2 << 12); // source: pager/direct user action
    send_client_message(
        context,
        window,
        context.atoms.net_moveresize_window,
        [
            flags,
            target.x as u32,
            target.y as u32,
            target.width,
            target.height,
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
    if context.atoms.net_active_window == 0 {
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
        if read_state(context, window) == expected {
            return Ok(WindowOutcome::Applied);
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
    if context.atoms.net_wm_state == 0 || (first == 0 && second == 0) {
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
    let bytes =
        get_property(context, context.root, context.atoms.net_client_list)?.ok_or_else(|| {
            WindowError::Unsupported {
                reason: "the X11 window manager does not expose _NET_CLIENT_LIST".to_owned(),
            }
        })?;
    Ok(x11_pure::parse_u32_array(&bytes))
}

fn read_active_window(context: &Context) -> Option<Window> {
    get_property(context, context.root, context.atoms.net_active_window)
        .ok()
        .flatten()
        .and_then(|bytes| x11_pure::parse_u32_array(&bytes).first().copied())
}

fn read_cardinal(context: &Context, window: Window, atom: u32) -> Option<u32> {
    if atom == 0 {
        return None;
    }
    get_property(context, window, atom)
        .ok()
        .flatten()
        .and_then(|bytes| x11_pure::parse_u32_array(&bytes).first().copied())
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

fn read_state(context: &Context, window: Window) -> X11State {
    let atoms = match get_property(context, window, context.atoms.net_wm_state) {
        Ok(Some(bytes)) => x11_pure::parse_u32_array(&bytes),
        _ => return X11State::Normal,
    };
    x11_pure::state_from_atoms(
        &atoms,
        context.atoms.net_wm_state_hidden,
        context.atoms.net_wm_state_maximized_vert,
        context.atoms.net_wm_state_maximized_horz,
        context.atoms.net_wm_state_fullscreen,
    )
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
    Ok(WindowBounds::new(
        i32::from(translated.dst_x),
        i32::from(translated.dst_y),
        u32::from(geometry.width),
        u32::from(geometry.height),
    ))
}

fn window_type_is_ignored(context: &Context, window: Window) -> bool {
    if context.atoms.net_wm_window_type == 0 {
        return false;
    }
    let Ok(Some(bytes)) = get_property(context, window, context.atoms.net_wm_window_type) else {
        return false;
    };
    let types = x11_pure::parse_u32_array(&bytes);
    types.contains(&context.atoms.net_wm_window_type_desktop)
        || types.contains(&context.atoms.net_wm_window_type_dock)
}

fn get_property(
    context: &Context,
    window: Window,
    property: u32,
) -> Result<Option<Vec<u8>>, WindowError> {
    if property == 0 {
        return Ok(None);
    }
    let reply = context
        .conn
        .get_property(
            false,
            window,
            property,
            u32::from(AtomEnum::ANY),
            0,
            MAX_PROPERTY_LONGS,
        )
        .map_err(|error| platform_error("X11 property query failed", error))?
        .reply()
        .map_err(|error| platform_error("X11 property query failed", error))?;
    if reply.format == 0 || reply.value.is_empty() {
        Ok(None)
    } else {
        Ok(Some(reply.value))
    }
}

fn work_areas(context: &Context) -> Vec<WorkArea> {
    let mut areas = randr_areas(context);
    if areas.is_empty() {
        areas = net_work_areas(context);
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

fn net_work_areas(context: &Context) -> Vec<WorkArea> {
    let desktop =
        read_cardinal(context, context.root, context.atoms.net_current_desktop).unwrap_or(0);
    let Ok(Some(bytes)) = get_property(context, context.root, context.atoms.net_workarea) else {
        return Vec::new();
    };
    let values = x11_pure::parse_u32_array(&bytes);
    x11_pure::work_area(&values, desktop)
        .map(|(x, y, width, height)| vec![WorkArea::new(x, y, width, height)])
        .unwrap_or_default()
}

fn area_tuples(areas: &[WorkArea]) -> Vec<(i32, i32, u32, u32)> {
    areas
        .iter()
        .map(|area| (area.x, area.y, area.width, area.height))
        .collect()
}

fn bounds_close(actual: WindowBounds, requested: WindowBounds) -> bool {
    (actual.x - requested.x).abs() <= GEOMETRY_TOLERANCE
        && (actual.y - requested.y).abs() <= GEOMETRY_TOLERANCE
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
    let (conn, screen) = x11rb::connect(None)
        .map_err(|error| platform_error("cannot connect to the X11 display", error))?;
    let root = conn.setup().roots[screen].root;
    let intern = |name: &str| -> Result<u32, WindowError> {
        conn.intern_atom(true, name.as_bytes())
            .map_err(|error| platform_error("X11 atom query failed", error))?
            .reply()
            .map(|reply| reply.atom)
            .map_err(|error| platform_error("X11 atom query failed", error))
    };
    let atoms = Atoms {
        net_client_list: intern("_NET_CLIENT_LIST")?,
        net_active_window: intern("_NET_ACTIVE_WINDOW")?,
        net_wm_name: intern("_NET_WM_NAME")?,
        net_wm_state: intern("_NET_WM_STATE")?,
        net_wm_state_hidden: intern("_NET_WM_STATE_HIDDEN")?,
        net_wm_state_maximized_vert: intern("_NET_WM_STATE_MAXIMIZED_VERT")?,
        net_wm_state_maximized_horz: intern("_NET_WM_STATE_MAXIMIZED_HORZ")?,
        net_wm_state_fullscreen: intern("_NET_WM_STATE_FULLSCREEN")?,
        net_moveresize_window: intern("_NET_MOVERESIZE_WINDOW")?,
        net_current_desktop: intern("_NET_CURRENT_DESKTOP")?,
        net_workarea: intern("_NET_WORKAREA")?,
        net_wm_pid: intern("_NET_WM_PID")?,
        net_wm_window_type: intern("_NET_WM_WINDOW_TYPE")?,
        net_wm_window_type_desktop: intern("_NET_WM_WINDOW_TYPE_DESKTOP")?,
        net_wm_window_type_dock: intern("_NET_WM_WINDOW_TYPE_DOCK")?,
        wm_class: intern("WM_CLASS")?,
        wm_name: intern("WM_NAME")?,
    };
    Ok(Context { conn, root, atoms })
}

fn is_wayland() -> bool {
    super::linux_session_is_wayland(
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
