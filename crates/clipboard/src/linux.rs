//! Session dispatch. Never substitute XWayland for a Wayland clipboard.

mod wayland;
mod x11;

use std::io;
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, atomic::AtomicBool};
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::io::Errno;
use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};

use crate::native::offer::{self, Scratch};
use crate::{
    CaptureCapabilities, CapturePolicy, CaptureSupport, ClipboardContent, ClipboardError,
    ClipboardSnapshot, ClipboardTransport, ImageEncoding,
};

const DEADLINE: Duration = Duration::from_secs(1);
const X11_LIMITS: &str = "local X11 with XFixes and standard selection targets";
const WAYLAND_LIMITS: &str =
    "one seat with ext-data-control or wlr-data-control; source app unknown";
const LOCAL_FILES: &str = "only bounded text/uri-list offers with local file URLs";

static SESSION: Mutex<Option<Session>> = Mutex::new(None);
static REPLAY: Mutex<()> = Mutex::new(());

struct ReplayOffer {
    data: Vec<(&'static str, Scratch)>,
}

impl ReplayOffer {
    fn from_content(content: &ClipboardContent) -> Result<Self, ClipboardError> {
        let mut data = vec![(offer::REPLAY_MARKER, Scratch(Vec::new()))];
        match content {
            ClipboardContent::Text(text)
                if text.len() <= offer::MAX_BYTES && !text.contains('\0') =>
            {
                for mime in ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"] {
                    data.push((mime, Scratch(text.as_bytes().to_vec())));
                }
            }
            ClipboardContent::Image {
                bytes,
                encoding: ImageEncoding::Png,
                ..
            } if !bytes.is_empty() && bytes.len() <= crate::model::MAX_IMAGE_BYTES => {
                data.push(("image/png", Scratch(bytes.clone())));
            }
            ClipboardContent::FileList(paths)
                if !paths.is_empty() && paths.len() <= offer::MAX_FILES =>
            {
                let mut list = Scratch(Vec::new());
                let mut gnome = Scratch(b"copy\n".to_vec());
                for (index, path) in paths.iter().enumerate() {
                    let uri = Scratch(offer::encode_file_url(path)?.into_bytes());
                    if uri.0.len() + list.0.len() + 2 > offer::MAX_BYTES {
                        return Err(offer::limit("clipboard file URL bytes"));
                    }
                    list.0.extend_from_slice(&uri.0);
                    list.0.extend_from_slice(b"\r\n");
                    if index != 0 {
                        gnome.0.push(b'\n');
                    }
                    gnome.0.extend_from_slice(&uri.0);
                }
                if gnome.0.len() > offer::MAX_BYTES {
                    return Err(offer::limit("clipboard file URL bytes"));
                }
                data.push((offer::URI_LIST, list));
                data.push((offer::GNOME_FILES, gnome));
                data.push(("application/x-kde-cutselection", Scratch(vec![b'0'])));
            }
            _ => {
                return Err(ClipboardError::InvalidArgument {
                    reason: "clipboard representation is unsupported or exceeds the replay limits",
                });
            }
        }
        Ok(Self { data })
    }
}

pub(crate) fn write(content: &ClipboardContent) -> Result<(), ClipboardError> {
    publish(content, None).map(|_| ())
}

struct PasteTarget {
    window: u32,
    dispatched: Arc<AtomicBool>,
}

pub(crate) fn write_x11(
    content: &ClipboardContent,
    target: u32,
) -> Result<crate::X11PasteSelection, ClipboardError> {
    let dispatched = Arc::new(AtomicBool::new(false));
    let owner = publish(
        content,
        Some(PasteTarget {
            window: target,
            dispatched: dispatched.clone(),
        }),
    )?;
    Ok(crate::X11PasteSelection { owner, dispatched })
}

fn publish(
    content: &ClipboardContent,
    paste_target: Option<PasteTarget>,
) -> Result<u32, ClipboardError> {
    let _guard = REPLAY
        .lock()
        .map_err(|_| failed("clipboard replay state"))?;
    let transport = transport();
    if paste_target.is_some() && transport != ClipboardTransport::X11 {
        return Err(unavailable("checked X11 paste requires an X11 session"));
    }
    let offer = ReplayOffer::from_content(content)?;
    let (publish, ready) = std::sync::mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("ansa-clipboard-owner".into())
        .spawn(move || match transport {
            ClipboardTransport::X11 => x11::serve(offer, paste_target, publish),
            ClipboardTransport::Wayland => wayland::serve(offer, publish),
            _ => {
                let _ = publish.send(Err(unavailable(
                    "no Linux graphical clipboard session detected",
                )));
            }
        })
        .map_err(|_| failed("start clipboard owner"))?;
    ready
        .recv()
        .map_err(|_| failed("start clipboard selection"))?
}

enum Session {
    // Both connection states are large; keep the enum small because it lives
    // inside a global mutex.
    X11(Box<x11::Reader>),
    Wayland(Box<wayland::Reader>),
}

fn transport() -> ClipboardTransport {
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let wayland_display = std::env::var_os("WAYLAND_DISPLAY").filter(|value| !value.is_empty());
    let wayland_socket = std::env::var_os("WAYLAND_SOCKET").filter(|value| !value.is_empty());
    if session.eq_ignore_ascii_case("wayland")
        || wayland_display.is_some()
        || wayland_socket.is_some()
    {
        ClipboardTransport::Wayland
    } else if session.eq_ignore_ascii_case("x11") || std::env::var_os("DISPLAY").is_some() {
        ClipboardTransport::X11
    } else {
        ClipboardTransport::Unsupported
    }
}

pub(crate) fn capabilities() -> CaptureCapabilities {
    let transport = transport();
    match with_session(transport, |session| match session {
        Session::X11(reader) => reader.probe(),
        Session::Wayland(reader) => reader.probe(),
    }) {
        Ok(()) => CaptureCapabilities::new(
            transport,
            CaptureSupport::Degraded {
                reason: match transport {
                    ClipboardTransport::X11 => X11_LIMITS,
                    ClipboardTransport::Wayland => WAYLAND_LIMITS,
                    _ => unreachable!(),
                },
            },
            CaptureSupport::Degraded {
                reason: LOCAL_FILES,
            },
        ),
        Err(error) => CaptureCapabilities::unavailable(
            transport,
            match error {
                ClipboardError::CaptureUnavailable { reason } => reason,
                _ => "desktop clipboard control could not be verified",
            },
        ),
    }
}

pub(crate) fn read(policy: Option<&CapturePolicy>) -> Result<ClipboardSnapshot, ClipboardError> {
    with_session(transport(), |session| match session {
        Session::X11(reader) => reader.read(policy),
        Session::Wayland(reader) => reader.read(policy),
    })
}

pub(crate) fn sequence() -> Result<u64, ClipboardError> {
    with_session(transport(), |session| match session {
        Session::X11(reader) => reader.sequence(),
        Session::Wayland(reader) => reader.sequence(),
    })
}

fn with_session<T>(
    transport: ClipboardTransport,
    action: impl FnOnce(&mut Session) -> Result<T, ClipboardError>,
) -> Result<T, ClipboardError> {
    let mut state = SESSION
        .lock()
        .map_err(|_| failed("desktop capture state"))?;
    let matches = matches!(
        (&*state, transport),
        (Some(Session::X11(_)), ClipboardTransport::X11)
            | (Some(Session::Wayland(_)), ClipboardTransport::Wayland)
    );
    if !matches {
        *state = match transport {
            ClipboardTransport::X11 => Some(Session::X11(Box::new(x11::Reader::open()?))),
            ClipboardTransport::Wayland => {
                Some(Session::Wayland(Box::new(wayland::Reader::open()?)))
            }
            _ => return Err(unavailable("no Linux graphical clipboard session detected")),
        };
    }
    let session = state.as_mut().expect("a matching desktop session");
    let result = action(session);
    // Retry the connection on the next call only for a failed native session.
    // Payload refusal, empty offers, races and timeout do not replace the
    // live generation or turn an unchanged selection into a new item.
    let dead = match session {
        Session::X11(reader) => reader.dead(),
        Session::Wayland(reader) => reader.dead(),
    };
    if dead {
        *state = None;
    }
    result
}

fn failed(operation: &'static str) -> ClipboardError {
    ClipboardError::CaptureFailed { operation }
}

fn unavailable(reason: &'static str) -> ClipboardError {
    ClipboardError::CaptureUnavailable { reason }
}

fn poll_until(fds: &mut [PollFd<'_>], deadline: Instant) -> io::Result<()> {
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let timeout = Timespec {
            tv_sec: remaining.as_secs().try_into().unwrap_or(i64::MAX),
            tv_nsec: remaining.subsec_nanos().into(),
        };
        match poll(fds, Some(&timeout)) {
            Ok(0) => return Err(io::ErrorKind::TimedOut.into()),
            Ok(_) => return Ok(()),
            Err(Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

fn connect_unix(address: &SocketAddrUnix, deadline: Instant) -> io::Result<UnixStream> {
    let socket = net::socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    match net::connect(&socket, address) {
        Ok(()) => {}
        Err(Errno::INPROGRESS) => {
            poll_until(&mut [PollFd::new(&socket, PollFlags::OUT)], deadline)?;
            net::sockopt::socket_error(&socket)??;
        }
        // AF_UNIX reports EAGAIN instead of waiting on a full accept queue.
        Err(error) => return Err(error.into()),
    }
    Ok(UnixStream::from(socket))
}

fn wait(fd: &impl AsFd, flags: PollFlags, deadline: Instant) -> io::Result<()> {
    poll_until(&mut [PollFd::new(fd, flags)], deadline)
}
