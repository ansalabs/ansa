//! Test-owned X11 client used by the opt-in Linux integration fixtures.
//!
//! The launcher excludes its own process, so native window tests need a
//! separate client. This helper creates one managed window and, in editor
//! mode, fetches CLIPBOARD after a real Ctrl+V key press. It never simulates a
//! successful placement or paste by itself.

use std::io::Write;
use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, KeyButMask, PropMode,
    SelectionNotifyEvent, Window, WindowClass, SELECTION_NOTIFY_EVENT,
};
use x11rb::protocol::Event;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::COPY_DEPTH_FROM_PARENT;

const PASTE_PROPERTY: &str = "_ANSA_TEST_PASTE";
const TIMEOUT: Duration = Duration::from_secs(5);

struct Config {
    title: String,
    class: String,
    fixed: bool,
    editor_output: Option<String>,
    own_text: Option<String>,
    width: u16,
    height: u16,
}

fn parse_args() -> Config {
    let mut config = Config {
        title: "ANSA X11 fixture".into(),
        class: "ansa-x11-fixture".into(),
        fixed: false,
        editor_output: None,
        own_text: None,
        width: 520,
        height: 360,
    };
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--title" => config.title = args.next().expect("--title value"),
            "--class" => config.class = args.next().expect("--class value"),
            "--fixed" => config.fixed = true,
            "--editor" => config.editor_output = Some(args.next().expect("--editor path")),
            "--own" => config.own_text = Some(args.next().expect("--own text")),
            "--size" => {
                let value = args.next().expect("--size value");
                let (width, height) = value.split_once('x').expect("WIDTHxHEIGHT");
                config.width = width.parse().expect("width");
                config.height = height.parse().expect("height");
            }
            other => panic!("unknown argument {other}"),
        }
    }
    config
}

fn intern<C: Connection>(conn: &C, name: &[u8]) -> u32 {
    conn.intern_atom(false, name)
        .expect("intern_atom request")
        .reply()
        .expect("intern_atom reply")
        .atom
}

fn main() {
    let config = parse_args();
    let (conn, screen) = x11rb::connect(None).expect("connect to the fixture display");
    let screen = &conn.setup().roots[screen];
    let window = conn.generate_id().expect("window id");
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        window,
        screen.root,
        40,
        40,
        config.width,
        config.height,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new()
            .background_pixel(screen.white_pixel)
            .event_mask(EventMask::EXPOSURE | EventMask::KEY_PRESS | EventMask::STRUCTURE_NOTIFY),
    )
    .expect("create window");
    let names = [
        "WM_NAME",
        "_NET_WM_NAME",
        "WM_CLASS",
        "_NET_WM_PID",
        "WM_PROTOCOLS",
        "WM_DELETE_WINDOW",
        "CLIPBOARD",
        "UTF8_STRING",
        "INCR",
        "WM_NORMAL_HINTS",
        "WM_SIZE_HINTS",
    ];
    let [wm_name, net_wm_name, wm_class, net_wm_pid, wm_protocols, delete_window, clipboard, utf8, incr, hints, size_hints] =
        names.map(|name| intern(&conn, name.as_bytes()));
    conn.change_property8(
        PropMode::REPLACE,
        window,
        wm_name,
        AtomEnum::STRING,
        config.title.as_bytes(),
    )
    .expect("WM_NAME");
    conn.change_property8(
        PropMode::REPLACE,
        window,
        net_wm_name,
        utf8,
        config.title.as_bytes(),
    )
    .expect("_NET_WM_NAME");
    let class = format!("{}\0{}\0", config.class, config.class);
    conn.change_property8(
        PropMode::REPLACE,
        window,
        wm_class,
        AtomEnum::STRING,
        class.as_bytes(),
    )
    .expect("WM_CLASS");
    conn.change_property32(
        PropMode::REPLACE,
        window,
        net_wm_pid,
        AtomEnum::CARDINAL,
        &[std::process::id()],
    )
    .expect("_NET_WM_PID");
    conn.change_property32(
        PropMode::REPLACE,
        window,
        wm_protocols,
        AtomEnum::ATOM,
        &[delete_window],
    )
    .expect("WM_PROTOCOLS");
    if config.fixed {
        // WM_NORMAL_HINTS layout: flags, x, y, width, height, min_w, min_h,
        // max_w, max_h, ... Each field is a CARD32.
        let mut hints_data = [0u8; 18 * 4];
        hints_data[0..4].copy_from_slice(&(1u32 << 4 | 1u32 << 5).to_ne_bytes()); // PMinSize | PMaxSize
        hints_data[12..16].copy_from_slice(&u32::from(config.width).to_ne_bytes());
        hints_data[16..20].copy_from_slice(&u32::from(config.height).to_ne_bytes());
        let width = u32::from(config.width);
        let height = u32::from(config.height);
        for (offset, value) in [
            (20, width),  // min_width
            (24, height), // min_height
            (28, width),  // max_width
            (32, height), // max_height
        ] {
            hints_data[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
        }
        conn.change_property(
            PropMode::REPLACE,
            window,
            hints,
            size_hints,
            32,
            u32::try_from(hints_data.len() / 4).expect("hint words"),
            &hints_data,
        )
        .expect("WM_NORMAL_HINTS");
    }
    conn.map_window(window).expect("map window");
    let targets = intern(&conn, b"TARGETS");
    let plain = intern(&conn, b"text/plain;charset=utf-8");
    let legacy_plain = intern(&conn, b"text/plain");
    if config.own_text.is_some() {
        conn.set_selection_owner(window, clipboard, x11rb::CURRENT_TIME)
            .expect("claim CLIPBOARD");
    }
    conn.flush().expect("flush window setup");
    println!("READY {window}");
    std::io::stdout().flush().expect("flush readiness");

    let paste_key = paste_keycode(&conn);
    let paste_property = intern(&conn, PASTE_PROPERTY.as_bytes());
    loop {
        let event = match conn.poll_for_event().expect("read fixture events") {
            Some(event) => event,
            None => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
        };
        match event {
            Event::Expose(event) if event.count == 0 => {
                if let Ok(cookie) = conn.clear_area(true, window, 0, 0, 0, 0) {
                    let _ = cookie.check();
                }
            }
            Event::KeyPress(event)
                if event.detail == paste_key && event.state.contains(KeyButMask::CONTROL) =>
            {
                let Some(path) = config.editor_output.as_deref() else {
                    continue;
                };
                match receive_clipboard(&conn, window, clipboard, utf8, paste_property, incr) {
                    Ok(value) => {
                        let mut file = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(path)
                            .expect("open paste output");
                        file.write_all(&value).expect("write paste output");
                        file.flush().expect("flush paste output");
                        println!("PASTED {}", value.len());
                        std::io::stdout().flush().expect("flush paste marker");
                    }
                    Err(reason) => {
                        eprintln!("ERROR {reason}");
                        std::process::exit(4);
                    }
                }
            }
            Event::SelectionRequest(request)
                if request.selection == clipboard && config.own_text.is_some() =>
            {
                let text = config.own_text.as_deref().unwrap_or_default();
                let property = if request.property == x11rb::NONE {
                    request.target
                } else {
                    request.property
                };
                let served = if request.target == targets {
                    conn.change_property32(
                        PropMode::REPLACE,
                        request.requestor,
                        property,
                        AtomEnum::ATOM,
                        &[targets, utf8, plain, legacy_plain],
                    )
                    .is_ok_and(|cookie| cookie.check().is_ok())
                } else if [utf8, plain, legacy_plain].contains(&request.target) {
                    conn.change_property8(
                        PropMode::REPLACE,
                        request.requestor,
                        property,
                        request.target,
                        text.as_bytes(),
                    )
                    .is_ok_and(|cookie| cookie.check().is_ok())
                } else {
                    false
                };
                let reply = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: request.time,
                    requestor: request.requestor,
                    selection: request.selection,
                    target: request.target,
                    property: if served { property } else { x11rb::NONE },
                };
                let _ = conn.send_event(false, request.requestor, EventMask::NO_EVENT, reply);
                let _ = conn.flush();
            }
            Event::SelectionClear(clear) if clear.selection == clipboard => {
                let _ = clear;
            }
            Event::ClientMessage(message)
                if message.type_ == wm_protocols
                    && message.format == 32
                    && message.data.as_data32()[0] == delete_window =>
            {
                return;
            }
            _ => {}
        }
    }
}

fn receive_clipboard(
    conn: &RustConnection,
    window: Window,
    clipboard: u32,
    utf8: u32,
    property: u32,
    incr: u32,
) -> Result<Vec<u8>, String> {
    conn.convert_selection(window, clipboard, utf8, property, x11rb::CURRENT_TIME)
        .map_err(|error| format!("convert request failed: {error}"))?;
    conn.flush()
        .map_err(|error| format!("flush failed: {error}"))?;
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if Instant::now() >= deadline {
            return Err("clipboard conversion timed out".into());
        }
        match conn
            .poll_for_event()
            .map_err(|error| format!("event read failed: {error}"))?
        {
            Some(Event::SelectionNotify(notify))
                if notify.requestor == window && notify.selection == clipboard =>
            {
                if notify.property == x11rb::NONE {
                    return Err("the clipboard owner refused the conversion".into());
                }
                let reply = conn
                    .get_property(false, window, notify.property, AtomEnum::ANY, 0, 1 << 20)
                    .map_err(|error| format!("property request failed: {error}"))?
                    .reply()
                    .map_err(|error| format!("property reply failed: {error}"))?;
                if reply.type_ == incr {
                    return Err("incremental transfer is unsupported by the fixture".into());
                }
                return Ok(reply.value);
            }
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

fn paste_keycode<C: Connection>(conn: &C) -> u8 {
    let setup = conn.setup();
    let first = setup.min_keycode;
    let count = setup.max_keycode - first + 1;
    let mapping = conn
        .get_keyboard_mapping(first, count)
        .expect("keyboard mapping request")
        .reply()
        .expect("keyboard mapping reply");
    let stride = usize::from(mapping.keysyms_per_keycode).max(1);
    mapping
        .keysyms
        .chunks_exact(stride)
        .position(|group| group[0] == u32::from(b'v'))
        .and_then(|index| u8::try_from(index).ok())
        .and_then(|index| first.checked_add(index))
        .expect("the fixture display maps the v key")
}
