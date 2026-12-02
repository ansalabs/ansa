//! Sway's local i3 IPC window tree and focus command.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use rustix::event::PollFlags;
use rustix::net::{sockopt, SocketAddrUnix};
use serde::{de::DeserializeOwned, Deserialize};

use crate::host_lifecycle::x11_transport::{connect_socket, ready};

use super::{
    display_containing, WindowAction, WindowBounds, WindowCapabilities, WindowCapability,
    WindowError, WindowInfo, WindowOutcome, WindowState, WorkArea,
};

const MAGIC: &[u8; 6] = b"i3-ipc";
const RUN_COMMAND: u32 = 0;
const GET_TREE: u32 = 4;
const MAX_REPLY: usize = 4 * 1024 * 1024;
const MAX_WINDOWS: usize = 512;
const TIMEOUT: Duration = Duration::from_millis(800);
const SCOPE: &str = "Sway IPC supports listing and focusing windows; ANSA does not change tiling or floating arrangements";

pub(super) fn selected() -> bool {
    super::x11_imp::is_wayland() && std::env::var_os("SWAYSOCK").is_some()
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Session {
    pid: rustix::process::Pid,
    device: u64,
    inode: u64,
}

struct Ipc {
    stream: UnixStream,
    session: Session,
    deadline: Instant,
}

impl Ipc {
    fn connect() -> io::Result<Self> {
        let path = std::env::var_os("SWAYSOCK")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or(io::ErrorKind::NotFound)?;
        let metadata = path.symlink_metadata()?;
        let uid = rustix::process::geteuid();
        if !metadata.file_type().is_socket() || metadata.uid() != uid.as_raw() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let deadline = Instant::now() + TIMEOUT;
        let stream = connect_socket(&SocketAddrUnix::new(&path)?, deadline)?;
        let peer = sockopt::socket_peercred(&stream)?;
        let current = path.symlink_metadata()?;
        if peer.uid != uid || current.ino() != metadata.ino() || current.dev() != metadata.dev() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(Self {
            stream,
            deadline,
            session: Session {
                pid: peer.pid,
                device: metadata.dev(),
                inode: metadata.ino(),
            },
        })
    }

    fn request<T: DeserializeOwned>(&mut self, kind: u32, payload: &[u8]) -> io::Result<T> {
        let mut header = [0; 14];
        header[..6].copy_from_slice(MAGIC);
        header[6..10].copy_from_slice(&(payload.len() as u32).to_ne_bytes());
        header[10..14].copy_from_slice(&kind.to_ne_bytes());
        self.write_all(&header)?;
        self.write_all(payload)?;
        self.read_exact(&mut header)?;
        let length = u32::from_ne_bytes(header[6..10].try_into().expect("IPC length")) as usize;
        let reply_kind = u32::from_ne_bytes(header[10..14].try_into().expect("IPC type"));
        if &header[..6] != MAGIC || reply_kind != kind || length > MAX_REPLY {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut message = vec![0; length];
        self.read_exact(&mut message)?;
        serde_json::from_slice(&message).map_err(|_| io::ErrorKind::InvalidData.into())
    }

    fn write_all(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            ready(&self.stream, PollFlags::OUT, self.deadline)?;
            match self.stream.write(data) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(count) => data = &data[count..],
                Err(error) if retryable(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn read_exact(&mut self, mut data: &mut [u8]) -> io::Result<()> {
        while !data.is_empty() {
            ready(&self.stream, PollFlags::IN, self.deadline)?;
            match self.stream.read(data) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(count) => data = &mut data[count..],
                Err(error) if retryable(&error) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn tree(&mut self) -> io::Result<Node> {
        let root: Node = self.request(GET_TREE, b"")?;
        if root.kind != "root" {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(root)
    }
}

fn retryable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
    )
}

#[derive(Deserialize)]
struct Rect {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
}

#[derive(Deserialize)]
struct WindowProperties {
    class: Option<String>,
}

#[derive(Deserialize)]
struct Node {
    id: u64,
    #[serde(rename = "type")]
    kind: String,
    name: Option<String>,
    app_id: Option<String>,
    window: Option<u32>,
    window_properties: Option<WindowProperties>,
    pid: Option<u32>,
    rect: Rect,
    #[serde(default)]
    focused: bool,
    #[serde(default)]
    fullscreen_mode: u32,
    #[serde(default)]
    nodes: Vec<Node>,
    #[serde(default)]
    floating_nodes: Vec<Node>,
}

impl Node {
    fn outputs(&self) -> Vec<WorkArea> {
        let mut areas: Vec<_> = self
            .nodes
            .iter()
            .filter(|node| {
                node.kind == "output"
                    && node.name.as_deref() != Some("__i3")
                    && node.rect.width > 0
                    && node.rect.height > 0
            })
            .map(|node| {
                let rect = &node.rect;
                WorkArea::new(rect.x, rect.y, rect.width, rect.height)
            })
            .collect();
        areas.sort_by_key(|area| (area.x, area.y, area.width, area.height));
        areas
    }

    fn windows<'a>(&'a self, windows: &mut Vec<&'a Node>) {
        if windows.len() >= MAX_WINDOWS {
            return;
        }
        if self.name.as_deref() == Some("__i3") && self.kind == "output" {
            return;
        }
        if matches!(self.kind.as_str(), "con" | "floating_con")
            && (self.app_id.is_some() || self.window.is_some())
            && self.pid != Some(std::process::id())
            && self.rect.width > 0
            && self.rect.height > 0
        {
            windows.push(self);
            return;
        }
        for node in self.nodes.iter().chain(&self.floating_nodes) {
            node.windows(windows);
        }
    }
}

#[derive(Default)]
struct Registry {
    session: Option<Session>,
    ids: HashMap<u64, u64>, // native container ID -> ANSA ID
    next_id: u64,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(Registry::default()));

fn unavailable(error: io::Error) -> WindowError {
    WindowError::Platform {
        reason: format!("Sway IPC did not complete the request: {}", error.kind()),
    }
}

fn registry() -> Result<std::sync::MutexGuard<'static, Registry>, WindowError> {
    REGISTRY.lock().map_err(|_| WindowError::Platform {
        reason: "Sway window identities are unavailable".into(),
    })
}

pub(super) fn capabilities() -> WindowCapabilities {
    let (enumerate, focus, displays) = match Ipc::connect().and_then(|mut ipc| ipc.tree()) {
        Ok(tree) => (
            WindowCapability::Available,
            WindowCapability::Degraded {
                reason: "Sway must confirm focus in the window tree".into(),
            },
            if tree.outputs().is_empty() {
                WindowCapability::TemporarilyUnavailable {
                    reason: "Sway reported no active outputs".into(),
                }
            } else {
                WindowCapability::Available
            },
        ),
        Err(error) => {
            let inactive = WindowCapability::TemporarilyUnavailable {
                reason: unavailable(error).reason(),
            };
            (inactive.clone(), inactive.clone(), inactive)
        }
    };
    WindowCapabilities {
        enumerate,
        focus,
        move_resize: WindowCapability::Unsupported {
            reason: SCOPE.into(),
        },
        displays,
    }
}

pub(super) fn list() -> Result<Vec<WindowInfo>, WindowError> {
    let mut registry = registry()?;
    let mut ipc = Ipc::connect().map_err(unavailable)?;
    let root = ipc.tree().map_err(unavailable)?;
    if registry.session != Some(ipc.session) {
        registry.ids.clear();
        registry.session = Some(ipc.session);
    }
    let mut windows = Vec::new();
    root.windows(&mut windows);
    let displays = root.outputs();
    let mut ids = HashMap::with_capacity(windows.len());
    let mut rows = Vec::with_capacity(windows.len());
    for window in windows {
        if ids.contains_key(&window.id) {
            continue;
        }
        let id = match registry.ids.get(&window.id) {
            Some(id) => *id,
            None => {
                registry.next_id += 1;
                registry.next_id
            }
        };
        ids.insert(window.id, id);
        let app = window
            .app_id
            .as_deref()
            .or_else(|| window.window_properties.as_ref()?.class.as_deref())
            .unwrap_or("");
        let rect = &window.rect;
        let bounds = WindowBounds::new(rect.x, rect.y, rect.width, rect.height);
        rows.push(WindowInfo::new(
            id,
            window.name.as_deref().unwrap_or(""),
            app,
            window.pid.unwrap_or_default(),
            bounds,
            window.focused,
            display_containing(bounds, &displays).map(|index| index as u32),
            if window.fullscreen_mode != 0 {
                WindowState::Fullscreen
            } else {
                WindowState::Normal
            },
        ));
    }
    registry.ids = ids;
    rows.sort_by_key(|row| !row.focused);
    Ok(rows)
}

pub(super) fn perform(id: u64, action: WindowAction) -> Result<WindowOutcome, WindowError> {
    if action != WindowAction::Focus {
        return Ok(WindowOutcome::Unsupported {
            reason: SCOPE.into(),
        });
    }
    let mut ipc = Ipc::connect().map_err(unavailable)?;
    let native = {
        let registry = registry()?;
        if registry.session != Some(ipc.session) {
            return Err(WindowError::NotFound { id });
        }
        registry
            .ids
            .iter()
            .find_map(|(&native, &opaque)| (opaque == id).then_some(native))
            .ok_or(WindowError::NotFound { id })?
    };
    if window_focused(&mut ipc, native)?.ok_or(WindowError::NotFound { id })? {
        return Ok(WindowOutcome::Applied);
    }
    #[derive(Deserialize)]
    struct Reply {
        success: bool,
    }
    // Only interpolate the numeric ID read from Sway. A title or app ID is
    // never used as an IPC selector or command.
    let command = format!("[con_id={native}] focus");
    let reply: Vec<Reply> = ipc
        .request(RUN_COMMAND, command.as_bytes())
        .map_err(unavailable)?;
    if !matches!(reply.as_slice(), [Reply { success: true }]) {
        return Ok(WindowOutcome::Denied {
            reason: "Sway rejected the focus request".into(),
        });
    }
    if matches!(window_focused(&mut ipc, native), Ok(Some(true))) {
        Ok(WindowOutcome::Applied)
    } else {
        Ok(WindowOutcome::Unverified {
            reason: "Sway accepted the request but did not confirm focus".into(),
        })
    }
}

fn window_focused(ipc: &mut Ipc, id: u64) -> Result<Option<bool>, WindowError> {
    let tree = ipc.tree().map_err(unavailable)?;
    let mut windows = Vec::new();
    tree.windows(&mut windows);
    Ok(windows
        .into_iter()
        .find(|window| window.id == id)
        .map(|window| window.focused))
}
