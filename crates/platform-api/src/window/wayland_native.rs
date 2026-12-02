//! Window operations for compositors exposing wlr-foreign-toplevel-management.
//! Retain protocol objects on one connection so an old row cannot refer to a
//! new toplevel, even if the compositor reuses an object number.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustix::event::PollFlags;
use rustix::net::SocketAddrUnix;
use wayland_client::backend::{ObjectId, WaylandError};
use wayland_client::protocol::{wl_callback, wl_registry, wl_seat};
use wayland_client::{
    delegate_noop, event_created_child, Connection, Dispatch, EventQueue, Proxy, QueueHandle,
};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1 as handle, zwlr_foreign_toplevel_manager_v1 as manager,
};

use super::{
    WindowAction, WindowBounds, WindowCapabilities, WindowCapability, WindowError, WindowInfo,
    WindowOutcome, WindowState,
};
use crate::host_lifecycle::x11_transport::{connect_socket, ready};

const TIMEOUT: Duration = Duration::from_millis(500);
const MAX_WINDOWS: usize = 512;
const MAX_GLOBALS: usize = 1024;
const NO_PROTOCOL: &str = "the compositor does not expose wlr-foreign-toplevel-management";
const NO_GEOMETRY: &str =
    "the foreign-toplevel protocol does not expose window geometry or output placement";
const LAUNCHER_ID: &str = "dev.ansa.launcher";

static SESSION: Mutex<Option<Session>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

struct Session {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    _registry: wl_registry::WlRegistry,
}

#[derive(Default)]
struct State {
    globals: usize,
    graphics_probe: Option<Vec<(u32, String, u32)>>,
    manager: Option<u32>,
    seats: HashMap<u32, wl_seat::WlSeat>,
    windows: HashMap<ObjectId, View>,
    stopped: bool,
}

#[derive(Clone, Default)]
struct Attributes {
    app: String,
    title: String,
    activated: bool,
    maximized: bool,
    minimized: bool,
    fullscreen: bool,
}

struct View {
    id: u64,
    proxy: handle::ZwlrForeignToplevelHandleV1,
    pending: Attributes,
    current: Option<Attributes>,
}

impl View {
    fn attributes(&self) -> Option<&Attributes> {
        self.current
            .as_ref()
            .filter(|row| !row.app.is_empty() && row.app != LAUNCHER_ID)
    }
}

fn unavailable(reason: &str) -> WindowError {
    WindowError::Platform {
        reason: reason.into(),
    }
}

fn socket_path() -> Option<PathBuf> {
    let display = match std::env::var_os("WAYLAND_DISPLAY") {
        Some(name) if !name.is_empty() => PathBuf::from(name),
        None if std::env::var_os("WAYLAND_SOCKET").is_none() => PathBuf::from("wayland-0"),
        _ => return None,
    };
    if display.is_absolute() {
        return Some(display);
    }
    let runtime = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    (runtime.is_absolute() && display.components().count() == 1 && display.file_name().is_some())
        .then(|| runtime.join(display))
}

impl Session {
    fn registry(state: State, deadline: Instant) -> Result<Self, WindowError> {
        let path =
            socket_path().ok_or_else(|| unavailable("no separate Wayland socket is available"))?;
        let address =
            SocketAddrUnix::new(path).map_err(|_| unavailable("invalid Wayland socket path"))?;
        let stream = connect_socket(&address, deadline)
            .map_err(|_| unavailable("could not connect to the Wayland socket"))?;
        let connection = Connection::from_socket(stream)
            .map_err(|_| unavailable("could not open a Wayland protocol connection"))?;
        let queue = connection.new_event_queue();
        let registry = connection.display().get_registry(&queue.handle(), ());
        let mut session = Self {
            connection,
            queue,
            state,
            _registry: registry,
        };
        session.sync(deadline)?;
        Ok(session)
    }

    fn open() -> Result<Self, WindowError> {
        let deadline = Instant::now() + TIMEOUT;
        let mut session = Self::registry(State::default(), deadline)?;
        if session.state.manager.is_none() {
            return Err(WindowError::Unsupported {
                reason: NO_PROTOCOL.into(),
            });
        }
        session.sync(deadline)?;
        Ok(session)
    }

    fn sync(&mut self, deadline: Instant) -> Result<(), WindowError> {
        let complete = Arc::new(AtomicBool::new(false));
        self.connection
            .display()
            .sync(&self.queue.handle(), Arc::clone(&complete));
        while let Err(error) = self.connection.flush() {
            if !is_would_block(&error) {
                return Err(unavailable("flush Wayland window requests"));
            }
            ready(
                &self.connection.backend().poll_fd(),
                PollFlags::OUT,
                deadline,
            )
            .map_err(|_| unavailable("Wayland window requests timed out"))?;
        }
        loop {
            if Instant::now() >= deadline {
                return Err(unavailable("Wayland window query timed out"));
            }
            self.queue
                .dispatch_pending(&mut self.state)
                .map_err(|_| unavailable("read Wayland window events"))?;
            if self.state.stopped {
                return Err(unavailable(
                    "the compositor stopped or exceeded the bounded window feed",
                ));
            }
            if complete.load(Ordering::Relaxed) {
                return Ok(());
            }
            if let Some(guard) = self.connection.prepare_read() {
                ready(&guard.connection_fd(), PollFlags::IN, deadline)
                    .map_err(|_| unavailable("Wayland window events timed out"))?;
                if let Err(error) = guard.read() {
                    if !is_would_block(&error) {
                        return Err(unavailable("the Wayland window connection closed"));
                    }
                }
            }
        }
    }
}

pub(crate) fn check_gpui_protocols() -> Result<(), String> {
    let session = Session::registry(
        State {
            graphics_probe: Some(Vec::new()),
            ..State::default()
        },
        Instant::now() + TIMEOUT,
    )
    .map_err(|error| error.to_string())?;
    let globals = session.state.graphics_probe.unwrap_or_default();
    let mut missing = Vec::new();
    // GPUI binds compositor 3..=6, xdg_wm_base 2..=5 and shm v1.
    // It also binds every seat/output and requires at least one seat.
    for (name, minimum) in [
        ("wl_compositor", 3),
        ("xdg_wm_base", 2),
        ("wl_shm", 1),
        ("wl_seat", 5),
        ("wl_output", 2),
    ] {
        let mut versions = globals
            .iter()
            .filter_map(|(_, interface, version)| (interface == name).then_some(*version));
        let actual = match name {
            "wl_seat" => versions.min().unwrap_or(0),
            "wl_output" => versions.min().unwrap_or(minimum),
            _ => versions.next().unwrap_or(0),
        };
        if actual < minimum {
            let advertised = if actual == 0 {
                "missing".into()
            } else {
                format!("v{actual}")
            };
            missing.push(format!("{name}: {advertised}, needs v{minimum}"));
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(format!("incompatible globals: {}", missing.join("; ")))
    }
}

fn is_would_block(error: &WaylandError) -> bool {
    matches!(error, WaylandError::Io(error) if error.kind() == ErrorKind::WouldBlock)
}

fn with_session<T>(
    action: impl FnOnce(&mut Session) -> Result<T, WindowError>,
) -> Result<T, WindowError> {
    let mut slot = SESSION
        .lock()
        .map_err(|_| unavailable("Wayland window connection state is unavailable"))?;
    if slot
        .as_mut()
        .is_some_and(|session| session.sync(Instant::now() + TIMEOUT).is_err())
    {
        *slot = None;
    }
    if slot.is_none() {
        *slot = Some(Session::open()?);
    }
    action(slot.as_mut().expect("Wayland session opened"))
}

pub(super) fn capabilities() -> WindowCapabilities {
    let route = with_session(|session| Ok(session.state.seats.len()));
    let (enumerate, focus) = match route {
        Ok(seats) => (WindowCapability::Available, focus_capability(seats)),
        Err(error) => {
            let unavailable = if matches!(error, WindowError::Unsupported { .. }) {
                WindowCapability::IntegrationRequired {
                    reason: error.reason(),
                }
            } else {
                WindowCapability::TemporarilyUnavailable {
                    reason: error.reason(),
                }
            };
            (unavailable.clone(), unavailable)
        }
    };
    let geometry = WindowCapability::Unsupported {
        reason: NO_GEOMETRY.into(),
    };
    WindowCapabilities {
        enumerate,
        focus,
        move_resize: geometry.clone(),
        displays: geometry,
    }
}

fn focus_capability(seats: usize) -> WindowCapability {
    if seats == 1 {
        WindowCapability::Degraded {
            reason: "the compositor may decline the foreign-toplevel activation request".into(),
        }
    } else {
        WindowCapability::Unsupported {
            reason: "foreign-toplevel activation requires one unambiguous Wayland seat".into(),
        }
    }
}

pub(super) fn list() -> Result<Vec<WindowInfo>, WindowError> {
    with_session(|session| {
        let mut rows: Vec<_> = session
            .state
            .windows
            .values()
            .filter_map(|view| {
                let row = view.attributes()?;
                let state = if row.minimized {
                    WindowState::Minimized
                } else if row.fullscreen {
                    WindowState::Fullscreen
                } else if row.maximized {
                    WindowState::Maximized
                } else {
                    WindowState::Normal
                };
                Some(WindowInfo::new(
                    view.id,
                    &row.title,
                    &row.app,
                    0,
                    WindowBounds::default(),
                    row.activated,
                    None,
                    state,
                ))
            })
            .collect();
        rows.sort_by_key(|row| (!row.focused, row.id));
        Ok(rows)
    })
}

pub(super) fn perform(id: u64, action: WindowAction) -> Result<WindowOutcome, WindowError> {
    let observed: fn(&Attributes) -> bool = match action {
        WindowAction::Focus => |row| row.activated,
        WindowAction::Minimize => |row| row.minimized,
        WindowAction::Maximize => |row| row.maximized,
        WindowAction::Restore => |row| !(row.minimized || row.maximized || row.fullscreen),
        _ => {
            return Ok(WindowOutcome::Unsupported {
                reason: NO_GEOMETRY.into(),
            })
        }
    };
    with_session(|session| {
        let view = session
            .state
            .windows
            .values()
            .find(|view| view.id == id)
            .ok_or(WindowError::NotFound { id })?;
        let row = view.attributes().ok_or(WindowError::NotFound { id })?;
        if observed(row) {
            return Ok(WindowOutcome::Applied);
        }
        let target = view.proxy.clone();
        match action {
            WindowAction::Focus => {
                let seats = &session.state.seats;
                if seats.len() != 1 {
                    return Ok(WindowOutcome::Unsupported {
                        reason: focus_capability(seats.len())
                            .reason()
                            .unwrap_or_default()
                            .into(),
                    });
                }
                target.activate(seats.values().next().expect("one Wayland seat"));
            }
            WindowAction::Minimize => target.set_minimized(),
            WindowAction::Maximize => target.set_maximized(),
            WindowAction::Restore => {
                if row.minimized {
                    target.unset_minimized();
                }
                if row.maximized {
                    target.unset_maximized();
                }
                if row.fullscreen && target.version() >= 2 {
                    target.unset_fullscreen();
                }
            }
            _ => unreachable!("unsupported actions return above"),
        }
        let deadline = Instant::now() + TIMEOUT;
        for attempt in 0..4 {
            if attempt != 0 {
                std::thread::sleep(Duration::from_millis(30));
            }
            if session.sync(deadline).is_err() {
                break;
            }
            let row = session
                .state
                .windows
                .get(&target.id())
                .and_then(View::attributes);
            if row.is_some_and(observed) {
                return Ok(WindowOutcome::Applied);
            }
            if row.is_none() {
                break;
            }
        }
        Ok(WindowOutcome::Unverified {
            reason: "the compositor did not confirm the requested window state".into(),
        })
    })
}

impl Dispatch<wl_callback::WlCallback, Arc<AtomicBool>> for State {
    fn event(
        _: &mut Self,
        _: &wl_callback::WlCallback,
        _: wl_callback::Event,
        complete: &Arc<AtomicBool>,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        complete.store(true, Ordering::Relaxed);
    }
}

delegate_noop!(State: ignore wl_seat::WlSeat);

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } => {
                state.globals += 1;
                if state.globals > MAX_GLOBALS {
                    state.stopped = true;
                } else if let Some(globals) = &mut state.graphics_probe {
                    globals.push((name, interface, version));
                } else if interface == manager::ZwlrForeignToplevelManagerV1::interface().name
                    && version > 0
                    && state.manager.is_none()
                {
                    let _: manager::ZwlrForeignToplevelManagerV1 =
                        registry.bind(name, version.min(2), queue, ());
                    state.manager = Some(name);
                } else if interface == "wl_seat" && version > 0 {
                    state
                        .seats
                        .insert(name, registry.bind(name, version.min(5), queue, ()));
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                if let Some(globals) = &mut state.graphics_probe {
                    globals.retain(|(global, _, _)| *global != name);
                }
                if state.manager == Some(name) {
                    state.stopped = true;
                }
                if let Some(seat) = state.seats.remove(&name) {
                    if seat.version() >= 5 {
                        seat.release();
                    }
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<manager::ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &manager::ZwlrForeignToplevelManagerV1,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            manager::Event::Toplevel { toplevel } if state.windows.len() < MAX_WINDOWS => {
                let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
                state.windows.insert(
                    toplevel.id(),
                    View {
                        id,
                        proxy: toplevel,
                        pending: Attributes::default(),
                        current: None,
                    },
                );
            }
            manager::Event::Toplevel { toplevel } => {
                toplevel.destroy();
                state.stopped = true;
            }
            manager::Event::Finished => state.stopped = true,
            _ => {}
        }
    }

    event_created_child!(State, manager::ZwlrForeignToplevelManagerV1, [
        manager::EVT_TOPLEVEL_OPCODE => (handle::ZwlrForeignToplevelHandleV1, ())
    ]);
}

impl Dispatch<handle::ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        proxy: &handle::ZwlrForeignToplevelHandleV1,
        event: handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, handle::Event::Closed) {
            state.windows.remove(&proxy.id());
            proxy.destroy();
            return;
        }
        let Some(view) = state.windows.get_mut(&proxy.id()) else {
            return;
        };
        match event {
            handle::Event::Title { title } => {
                view.pending.title = title.chars().take(super::MAX_WINDOW_TITLE_CHARS).collect()
            }
            handle::Event::AppId { app_id } => {
                view.pending.app = app_id.chars().take(super::MAX_WINDOW_APP_CHARS).collect()
            }
            handle::Event::Done => view.current = Some(view.pending.clone()),
            handle::Event::State { state } => {
                let (values, _) = state.as_chunks::<4>();
                let has = |kind: handle::State| {
                    values
                        .iter()
                        .any(|bytes| u32::from_ne_bytes(*bytes) == kind as u32)
                };
                view.pending.activated = has(handle::State::Activated);
                view.pending.minimized = has(handle::State::Minimized);
                view.pending.maximized = has(handle::State::Maximized);
                view.pending.fullscreen = has(handle::State::Fullscreen);
            }
            _ => {}
        }
    }
}
