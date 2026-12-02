//! Opt-in native X11 fixtures against Openbox on a disposable display.
//!
//! Every check reads the resulting geometry or EWMH state through a separate
//! X11 connection instead of trusting the adapter's own return value. Run
//! through `scripts/linux/test-x11-window-management.sh`.

#![cfg(target_os = "linux")]

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ansa_clipboard::{read_clipboard_snapshot, ClipboardContent, SnapshotContent};
use ansa_platform_api::window::management::{
    apply_x11_with_preferences, capture_x11_window, command, Gaps, Operation, Preferences, Region,
    X11PlacementTarget,
};
use ansa_platform_api::window::{
    list_windows, perform_window_action, WindowAction, WindowBounds, WindowOutcome, WorkArea,
};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, Window};
use x11rb::rust_connection::RustConnection;

const TOLERANCE: u32 = 2;

struct Fixture {
    child: Child,
    title: String,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn helper_binary() -> PathBuf {
    let mut path = std::env::current_exe().expect("test executable path");
    path.pop();
    path.pop();
    path.push("examples");
    path.push("x11_test_window");
    assert!(
        path.is_file(),
        "build the fixture first: {}",
        path.display()
    );
    path
}

fn spawn(title: &str, class: &str, extra: &[&str]) -> Fixture {
    let child = Command::new(helper_binary())
        .args(["--title", title, "--class", class])
        .args(extra)
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start the X11 fixture window");
    Fixture {
        child,
        title: title.to_owned(),
    }
}

fn rows_for(fixture: &Fixture) -> Vec<ansa_platform_api::window::WindowInfo> {
    list_windows()
        .expect("enumerate X11 windows")
        .into_iter()
        .filter(|row| row.pid == fixture.child.id() && row.title == fixture.title)
        .collect()
}

fn wait_for_rows(fixture: &Fixture, count: usize) -> Vec<ansa_platform_api::window::WindowInfo> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let rows = rows_for(fixture);
        if rows.len() >= count {
            return rows;
        }
        assert!(Instant::now() < deadline, "fixture window did not appear");
        thread::sleep(Duration::from_millis(50));
    }
}

fn target_for(fixture: &Fixture) -> (u64, u32, X11PlacementTarget) {
    let rows = wait_for_rows(fixture, 1);
    let row = &rows[0];
    let target = capture_x11_window(row.id, row.pid)
        .expect("capture the fixture target")
        .expect("the fixture window is a managed target");
    (row.id, row.pid, target)
}

fn focus(id: u64) -> WindowOutcome {
    let outcome = perform_window_action(id, WindowAction::Focus).expect("focus request");
    assert_eq!(outcome, WindowOutcome::Applied, "focus was not observed");
    outcome
}

struct X {
    conn: RustConnection,
    root: Window,
}

impl X {
    fn open() -> Self {
        let (conn, screen) = x11rb::connect(None).expect("independent X11 connection");
        let root = conn.setup().roots[screen].root;
        Self { conn, root }
    }

    fn atom(&self, name: &str) -> u32 {
        self.conn
            .intern_atom(false, name.as_bytes())
            .expect("atom request")
            .reply()
            .expect("atom reply")
            .atom
    }

    fn cardinals(&self, window: Window, atom: u32) -> Vec<u32> {
        let Ok(cookie) = self
            .conn
            .get_property(false, window, atom, AtomEnum::CARDINAL, 0, 64)
        else {
            return Vec::new();
        };
        let Ok(reply) = cookie.reply() else {
            return Vec::new();
        };
        reply
            .value32()
            .map(|values| values.collect())
            .unwrap_or_default()
    }

    fn cardinal(&self, window: Window, atom: u32) -> Option<u32> {
        self.cardinals(window, atom).first().copied()
    }

    fn atoms(&self, window: Window, atom: u32) -> Vec<u32> {
        let Ok(cookie) = self
            .conn
            .get_property(false, window, atom, AtomEnum::ATOM, 0, 256)
        else {
            return Vec::new();
        };
        let Ok(reply) = cookie.reply() else {
            return Vec::new();
        };
        reply
            .value32()
            .map(|values| values.collect())
            .unwrap_or_default()
    }

    fn supported(&self) -> HashSet<u32> {
        self.atoms(self.root, self.atom("_NET_SUPPORTED"))
            .into_iter()
            .collect()
    }

    fn work_area(&self) -> WorkArea {
        let desktop = self
            .cardinal(self.root, self.atom("_NET_CURRENT_DESKTOP"))
            .unwrap_or(0);
        let values = self.cardinals(self.root, self.atom("_NET_WORKAREA"));
        let index = usize::try_from(desktop).expect("desktop index") * 4;
        let area = values.get(index..index + 4).expect("_NET_WORKAREA entry");
        WorkArea::new(area[0] as i32, area[1] as i32, area[2], area[3])
    }

    /// Outer frame rectangle read from the client geometry, the translated
    /// origin and `_NET_FRAME_EXTENTS`, independently of the adapter.
    fn bounds(&self, window: Window) -> WindowBounds {
        let geometry = self
            .conn
            .get_geometry(window)
            .expect("geometry request")
            .reply()
            .expect("geometry reply");
        let translated = self
            .conn
            .translate_coordinates(window, self.root, 0, 0)
            .expect("translate request")
            .reply()
            .expect("translate reply");
        let extents = self.cardinals(window, self.atom("_NET_FRAME_EXTENTS"));
        let [left, right, top, bottom] = [0, 1, 2, 3].map(|index| {
            extents
                .get(index)
                .copied()
                .and_then(|value| i32::try_from(value).ok())
                .unwrap_or(0)
        });
        WindowBounds::new(
            i32::from(translated.dst_x) - left,
            i32::from(translated.dst_y) - top,
            u32::from(geometry.width) + left.unsigned_abs() + right.unsigned_abs(),
            u32::from(geometry.height) + top.unsigned_abs() + bottom.unsigned_abs(),
        )
    }

    fn state(&self, window: Window) -> HashSet<u32> {
        self.atoms(window, self.atom("_NET_WM_STATE"))
            .into_iter()
            .collect()
    }

    fn has_state(&self, window: Window, name: &str) -> bool {
        self.state(window).contains(&self.atom(name))
    }

    fn active(&self) -> Option<u32> {
        let reply = self
            .conn
            .get_property(
                false,
                self.root,
                self.atom("_NET_ACTIVE_WINDOW"),
                AtomEnum::WINDOW,
                0,
                1,
            )
            .ok()?
            .reply()
            .ok()?;
        reply.value32().and_then(|mut values| values.next())
    }
}

fn region(left: u8, top: u8, right: u8, bottom: u8) -> Region {
    Region::from_edges([left, top, right, bottom]).expect("bounded region")
}

fn assert_close(actual: WindowBounds, expected: WindowBounds) {
    assert!(
        actual.x.abs_diff(expected.x) <= TOLERANCE
            && actual.y.abs_diff(expected.y) <= TOLERANCE
            && actual.width.abs_diff(expected.width) <= TOLERANCE
            && actual.height.abs_diff(expected.height) <= TOLERANCE,
        "expected {expected:?}, observed {actual:?}"
    );
}

fn apply(target: &X11PlacementTarget, operation: Operation) -> WindowOutcome {
    apply_x11_with_preferences(target, operation, Preferences::default())
        .expect("placement request")
}

#[test]
#[ignore = "requires a disposable Xvfb/Openbox session; changes keyboard mapping and uses XTest"]
fn x11_shortcut_delivery_conflict_remap_and_release() {
    use ansa_platform_api::hotkey::{HotkeyBinding, HotkeyError, HotkeyRegistration};
    use x11rb::protocol::xproto::{KEY_PRESS_EVENT, KEY_RELEASE_EVENT};
    use x11rb::protocol::xtest::ConnectionExt as _;

    let client = spawn("Shortcut receiver", "ansa-shortcut-fixture", &[]);
    focus(wait_for_rows(&client, 1)[0].id);
    let (conn, screen) = x11rb::connect(None).expect("independent XTest connection");
    let setup = conn.setup();
    let root = setup.roots[screen].root;
    let first = setup.min_keycode;
    let count = setup.max_keycode - first + 1;
    let keymap = conn
        .get_keyboard_mapping(first, count)
        .unwrap()
        .reply()
        .unwrap();
    let stride = usize::from(keymap.keysyms_per_keycode);
    let keycode = |symbol| {
        first
            + keymap
                .keysyms
                .chunks_exact(stride)
                .position(|row| row[0] == symbol)
                .expect("fixture keysym in unshifted group") as u8
    };
    let ctrl = keycode(0xffe3);
    let shift = keycode(0xffe1);
    let f11 = keycode(0xffc8);
    let next = f11
        .checked_add(1)
        .filter(|&n| n <= setup.max_keycode)
        .unwrap();
    let chord = |key| {
        for (event, code) in [
            (KEY_PRESS_EVENT, ctrl),
            (KEY_PRESS_EVENT, shift),
            (KEY_PRESS_EVENT, key),
            (KEY_RELEASE_EVENT, key),
            (KEY_RELEASE_EVENT, shift),
            (KEY_RELEASE_EVENT, ctrl),
        ] {
            conn.xtest_fake_input(event, code, 0, root, 0, 0, 0)
                .unwrap()
                .check()
                .unwrap();
        }
    };
    let binding = HotkeyBinding::parse("Control+Shift+F11").unwrap();
    let (send, received) = std::sync::mpsc::channel();
    let registration = HotkeyRegistration::register_binding(binding, move |event| {
        let _ = send.send(event);
    })
    .expect("register original shortcut");
    assert!(matches!(
        HotkeyRegistration::register_binding(binding, |_| {}),
        Err(HotkeyError::Conflict(conflict)) if conflict == binding
    ));
    chord(f11);
    assert!(registration.accepts(received.recv_timeout(Duration::from_secs(1)).unwrap()));

    let original = &keymap.keysyms[usize::from(f11 - first) * stride..][..2 * stride];
    let mut swapped = original.to_vec();
    swapped.rotate_left(stride);
    let map = |symbols| {
        conn.change_keyboard_mapping(2, f11, keymap.keysyms_per_keycode, symbols)
            .unwrap()
            .check()
            .unwrap();
    };
    map(&swapped);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        chord(next);
        if let Ok(event) = received.recv_timeout(Duration::from_millis(50)) {
            assert!(registration.accepts(event));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "shortcut did not follow the new mapping"
        );
    }
    chord(f11);
    assert!(received.recv_timeout(Duration::from_millis(100)).is_err());
    drop(registration);
    map(original);
    HotkeyRegistration::register_binding(binding, |_| {}).expect("grab released at unregistration");
}

#[test]
#[ignore = "requires Xvfb plus Openbox; creates test-owned X11 windows"]
fn enumerates_places_and_focuses_identical_titles() {
    let x = X::open();
    let supported = x.supported();
    for atom in [
        "_NET_CLIENT_LIST",
        "_NET_ACTIVE_WINDOW",
        "_NET_MOVERESIZE_WINDOW",
        "_NET_WM_STATE",
        "_NET_WM_ALLOWED_ACTIONS",
    ] {
        assert!(supported.contains(&x.atom(atom)), "{atom} not advertised");
    }

    let title = format!("ANSA identical {}", std::process::id());
    let first = spawn(&title, "ansa-fixture", &[]);
    let second = spawn(&title, "ansa-fixture", &[]);
    let first_rows = wait_for_rows(&first, 1);
    wait_for_rows(&second, 1);
    let rows = rows_for(&first);
    let mut all = rows;
    all.extend(rows_for(&second));
    assert_eq!(all.len(), 2, "two same-titled windows must stay distinct");
    assert_ne!(all[0].id, all[1].id);

    let work = x.work_area();
    let left = region(0, 0, 60, 120).bounds(work, Gaps::default());
    let right = region(60, 0, 120, 120).bounds(work, Gaps::default());

    for (row, expected) in [(&all[0], left), (&all[1], right)] {
        let target = capture_x11_window(row.id, row.pid)
            .expect("capture")
            .expect("managed target");
        let operation = if expected == left {
            command("left-half").unwrap().operation
        } else {
            command("right-half").unwrap().operation
        };
        assert_eq!(apply(&target, operation), WindowOutcome::Applied);
        assert_close(x.bounds(row.id as u32), expected);
    }

    let target_id = first_rows[0].id;
    focus(target_id);
    assert_eq!(x.active(), Some(target_id as u32));
    let captured = ansa_platform_api::window::management::capture_x11_placement_target()
        .expect("capture foreground")
        .expect("foreground is a managed target");
    assert_eq!(captured.window_id(), target_id);
}

#[test]
#[ignore = "requires Xvfb plus Openbox; creates test-owned X11 windows"]
fn applies_fractional_and_directional_layouts() {
    let x = X::open();
    let fixture = spawn("ANSA layout fixture", "ansa-fixture", &[]);
    let (id, _, target) = target_for(&fixture);
    let work = x.work_area();
    let window = id as u32;

    for definition in ansa_platform_api::window::management::COMMANDS {
        let Operation::Tile(region) = definition.operation else {
            continue;
        };
        assert_eq!(
            apply(&target, definition.operation),
            WindowOutcome::Applied,
            "{} was not applied",
            definition.id
        );
        assert_close(x.bounds(window), region.bounds(work, Gaps::default()));
    }

    for (id, expected) in [
        ("center", None),
        ("almost-maximize", None),
        ("reasonable-size", None),
    ] {
        let operation = command(id).unwrap().operation;
        assert_eq!(apply(&target, operation), WindowOutcome::Applied, "{id}");
        let bounds = x.bounds(window);
        match expected {
            Some(expected) => assert_close(bounds, expected),
            None => {
                assert!(bounds.width < work.width && bounds.height < work.height);
                assert!(bounds.x >= work.x && bounds.y >= work.y);
            }
        }
    }

    let before = x.bounds(window);
    assert_eq!(
        apply(&target, command("larger").unwrap().operation),
        WindowOutcome::Applied
    );
    assert!(x.bounds(window).width > before.width);
    let grown = x.bounds(window);
    assert_eq!(
        apply(&target, command("smaller").unwrap().operation),
        WindowOutcome::Applied
    );
    assert!(x.bounds(window).width < grown.width);

    for (id, check) in [
        (
            "move-left",
            (|b: WindowBounds, w: WorkArea| b.x.abs_diff(w.x) <= TOLERANCE) as fn(_, _) -> bool,
        ),
        ("move-right", |b, w| {
            (b.x + b.width as i32).abs_diff(w.x + w.width as i32) <= TOLERANCE
        }),
        ("move-up", |b, w| b.y.abs_diff(w.y) <= TOLERANCE),
        ("move-down", |b, w| {
            (b.y + b.height as i32).abs_diff(w.y + w.height as i32) <= TOLERANCE
        }),
        ("move-top-left", |b, w| {
            b.x.abs_diff(w.x) <= TOLERANCE && b.y.abs_diff(w.y) <= TOLERANCE
        }),
        ("move-bottom-right", |b, w| {
            (b.x + b.width as i32).abs_diff(w.x + w.width as i32) <= TOLERANCE
                && (b.y + b.height as i32).abs_diff(w.y + w.height as i32) <= TOLERANCE
        }),
    ] {
        assert_eq!(
            apply(&target, command(id).unwrap().operation),
            WindowOutcome::Applied,
            "{id}"
        );
        assert!(check(x.bounds(window), work), "{id} did not align");
    }

    assert_eq!(
        apply(&target, command("maximize-width").unwrap().operation),
        WindowOutcome::Applied
    );
    assert!(x.bounds(window).width.abs_diff(work.width) <= TOLERANCE);
    assert_eq!(
        apply(&target, command("maximize-height").unwrap().operation),
        WindowOutcome::Applied
    );
    assert!(x.bounds(window).height.abs_diff(work.height) <= TOLERANCE);
}

#[test]
#[ignore = "requires Xvfb plus Openbox; creates test-owned X11 windows"]
fn cycles_fractions_applies_gaps_and_undoes() {
    let x = X::open();
    let fixture = spawn("ANSA cycle fixture", "ansa-fixture", &[]);
    let (id, _, target) = target_for(&fixture);
    let window = id as u32;
    let work = x.work_area();
    let original = x.bounds(window);
    let left = command("left-half").unwrap().operation;
    let cycling = Preferences {
        cycle_fractions: true,
        ..Preferences::default()
    };

    let widths = [60u32, 80, 40].map(|right| {
        assert_eq!(
            apply_x11_with_preferences(&target, left, cycling).expect("cycle"),
            WindowOutcome::Applied
        );
        let bounds = x.bounds(window);
        assert_close(
            bounds,
            region(0, 0, right as u8, 120).bounds(work, Gaps::default()),
        );
        bounds.width
    });
    assert!(widths[0] < widths[1] && widths[2] < widths[0]);

    let gaps = Gaps {
        horizontal: 16,
        vertical: 16,
        edge_horizontal: 16,
        edge_vertical: 16,
    };
    let spaced = Preferences {
        gaps,
        ..Preferences::default()
    };
    assert_eq!(
        apply_x11_with_preferences(&target, left, spaced).expect("gaps"),
        WindowOutcome::Applied
    );
    assert_close(x.bounds(window), region(0, 0, 60, 120).bounds(work, gaps));

    assert_eq!(
        apply(&target, command("right-half").unwrap().operation),
        WindowOutcome::Applied
    );
    assert_eq!(
        apply(&target, command("undo").unwrap().operation),
        WindowOutcome::Applied,
        "undo should restore the pre-ANSA geometry"
    );
    assert_close(x.bounds(window), original);
    assert_eq!(
        apply(&target, command("undo").unwrap().operation),
        WindowOutcome::Denied {
            reason: "no unchanged ANSA placement to undo".into()
        }
    );
}

#[test]
#[ignore = "requires Xvfb plus Openbox; creates test-owned X11 windows"]
fn state_operations_round_trip() {
    let x = X::open();
    let fixture = spawn("ANSA state fixture", "ansa-fixture", &[]);
    let (id, _, target) = target_for(&fixture);
    let window = id as u32;

    assert_eq!(
        apply(&target, command("maximize").unwrap().operation),
        WindowOutcome::Applied
    );
    assert!(x.has_state(window, "_NET_WM_STATE_MAXIMIZED_VERT"));
    assert_eq!(
        apply(&target, command("restore").unwrap().operation),
        WindowOutcome::Applied
    );
    assert!(!x.has_state(window, "_NET_WM_STATE_MAXIMIZED_VERT"));

    assert_eq!(
        apply(&target, command("fullscreen").unwrap().operation),
        WindowOutcome::Applied
    );
    assert!(x.has_state(window, "_NET_WM_STATE_FULLSCREEN"));
    assert_eq!(
        apply(&target, command("restore").unwrap().operation),
        WindowOutcome::Applied
    );
    assert!(!x.has_state(window, "_NET_WM_STATE_FULLSCREEN"));

    assert_eq!(
        apply(&target, command("topmost").unwrap().operation),
        WindowOutcome::Applied
    );
    assert!(x.has_state(window, "_NET_WM_STATE_ABOVE"));
    assert_eq!(
        apply(&target, command("topmost").unwrap().operation),
        WindowOutcome::Applied
    );
    assert!(!x.has_state(window, "_NET_WM_STATE_ABOVE"));

    assert_eq!(
        apply(&target, command("minimize").unwrap().operation),
        WindowOutcome::Applied
    );
    assert!(x.has_state(window, "_NET_WM_STATE_HIDDEN"));
    let denied = apply(&target, command("left-half").unwrap().operation);
    assert!(matches!(denied, WindowOutcome::Denied { .. }));
    assert_eq!(
        apply(&target, command("restore").unwrap().operation),
        WindowOutcome::Applied
    );
    assert!(!x.has_state(window, "_NET_WM_STATE_HIDDEN"));

    // A maximized window is unmaximized before a freeform placement.
    assert_eq!(
        apply(&target, command("maximize").unwrap().operation),
        WindowOutcome::Applied
    );
    assert_eq!(
        apply(&target, command("left-half").unwrap().operation),
        WindowOutcome::Applied
    );
    assert_close(
        x.bounds(window),
        region(0, 0, 60, 120).bounds(x.work_area(), Gaps::default()),
    );
}

#[test]
#[ignore = "requires Xvfb plus Openbox; creates test-owned X11 windows"]
fn close_requests_client_delete_and_rejects_closed_targets() {
    let x = X::open();
    let mut fixture = spawn("ANSA close fixture", "ansa-fixture", &[]);
    let (id, _, target) = target_for(&fixture);

    assert_eq!(
        apply(&target, command("close").unwrap().operation),
        WindowOutcome::Applied
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if fixture
            .child
            .try_wait()
            .expect("wait for fixture")
            .is_some()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "client did not honor WM_DELETE_WINDOW"
        );
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        matches!(
            capture_x11_window(id, fixture.child.id()),
            Err(ansa_platform_api::window::WindowError::NotFound { .. }) | Ok(None)
        ),
        "the closed client must not stay targetable"
    );
    let error = apply_x11_with_preferences(
        &target,
        command("left-half").unwrap().operation,
        Preferences::default(),
    );
    assert!(matches!(
        error,
        Err(ansa_platform_api::window::WindowError::NotFound { .. })
    ));
    let _ = x;
}

#[test]
#[ignore = "requires Xvfb plus Openbox; creates test-owned X11 windows"]
fn fixed_size_window_keeps_its_width() {
    let fixture = spawn(
        "ANSA fixed fixture",
        "ansa-fixture",
        &["--fixed", "--size", "360x240"],
    );
    let (id, _, target) = target_for(&fixture);
    let before = X::open().bounds(id as u32);
    let outcome = apply(&target, command("left-half").unwrap().operation);
    let after = X::open().bounds(id as u32);
    assert_eq!(before.width, after.width, "size hints were not respected");
    eprintln!("fixed-size placement outcome: {outcome}");
}

#[test]
#[ignore = "requires Xvfb plus Openbox; creates test-owned X11 windows"]
fn names_switches_and_moves_between_workspaces() {
    use ansa_platform_api::window::management::{
        switch_x11_workspace, x11_workspaces, X11WorkspaceSelection,
    };
    use x11rb::protocol::xproto::PropMode;
    use x11rb::wrapper::ConnectionExt as _;

    let x = X::open();
    let current_atom = x.atom("_NET_CURRENT_DESKTOP");
    let count = x
        .cardinal(x.root, x.atom("_NET_NUMBER_OF_DESKTOPS"))
        .expect("Openbox desktop count");
    assert!(count > 1, "fixture needs at least two workspaces");
    x.conn
        .change_property8(
            PropMode::REPLACE,
            x.root,
            x.atom("_NET_DESKTOP_NAMES"),
            x.atom("UTF8_STRING"),
            "Planning\0Édition\0".as_bytes(),
        )
        .unwrap()
        .check()
        .unwrap();
    let original = x.cardinal(x.root, current_atom).unwrap();
    let snapshot = x11_workspaces().unwrap();
    assert_eq!(snapshot.current, original);
    assert_eq!(snapshot.names.len(), count as usize);
    assert_eq!(&snapshot.names[..2], ["Planning", "Édition"]);

    let switch = |selection, expected| {
        assert_eq!(
            switch_x11_workspace(selection).unwrap(),
            WindowOutcome::Applied
        );
        assert_eq!(x.cardinal(x.root, current_atom), Some(expected));
    };
    switch(X11WorkspaceSelection::Index(0), 0);
    switch(X11WorkspaceSelection::Step(-1), count - 1);
    switch(X11WorkspaceSelection::Step(1), 0);
    switch(X11WorkspaceSelection::Index(1), 1);
    assert!(matches!(
        switch_x11_workspace(X11WorkspaceSelection::Index(count)).unwrap(),
        WindowOutcome::Denied { .. }
    ));
    assert_eq!(x.cardinal(x.root, current_atom), Some(1));

    let fixture = spawn("ANSA workspace fixture", "ansa-fixture", &[]);
    let (id, _, target) = target_for(&fixture);
    let window = id as u32;
    let desktop_atom = x.atom("_NET_WM_DESKTOP");
    let desktop = x.cardinal(window, desktop_atom).unwrap();
    assert_eq!(
        apply(&target, command("next-workspace").unwrap().operation),
        WindowOutcome::Applied
    );
    let moved = x.cardinal(window, desktop_atom).unwrap();
    assert_eq!(moved, (desktop + 1) % count);
    assert_eq!(
        apply(&target, command("previous-workspace").unwrap().operation),
        WindowOutcome::Applied
    );
    assert_eq!(x.cardinal(window, desktop_atom).unwrap(), desktop);
    assert_eq!(
        apply(&target, Operation::Workspace(0)),
        WindowOutcome::Applied
    );
    assert_eq!(x.cardinal(window, desktop_atom), Some(0));
    assert_eq!(
        x.cardinal(x.root, current_atom),
        Some(1),
        "moving does not switch workspaces"
    );
    assert!(matches!(
        apply(&target, Operation::Workspace(count)),
        WindowOutcome::Denied { .. }
    ));
    assert_eq!(x.cardinal(window, desktop_atom), Some(0));
    switch(X11WorkspaceSelection::Index(original), original);
}

fn editor_fixture(output: &std::path::Path, own: Option<&str>) -> Fixture {
    let mut args = vec!["--editor", output.to_str().expect("utf-8 path")];
    if let Some(text) = own {
        args.extend(["--own", text]);
    }
    spawn("ANSA paste fixture", "ansa-paste-fixture", &args)
}

fn read_text() -> Option<String> {
    match &read_clipboard_snapshot().ok()?.content {
        SnapshotContent::Text(text) => Some(text.clone()),
        _ => None,
    }
}

fn wait_for_file(path: &std::path::Path, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if std::fs::read_to_string(path).is_ok_and(|text| text == expected) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "editor did not receive {expected:?}; file held {:?}",
            std::fs::read_to_string(path).unwrap_or_default()
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
#[ignore = "requires Xvfb, Openbox and XTest; creates a test-owned editor window"]
fn snippet_paste_inserts_and_restores_the_previous_selection() {
    let x = X::open();
    let directory = std::env::temp_dir().join(format!("ansa-paste-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("temp dir");
    let output = directory.join("pasted.txt");
    let fixture = editor_fixture(&output, Some("before"));
    let (id, _, _) = target_for(&fixture);

    focus(id);
    let target = ansa_platform_api::window::management::capture_x11_placement_target()
        .expect("capture foreground")
        .expect("editor is a managed target");

    let snippet = "ANSA Ünïcode snippet\nsecond line";
    let outcome = ansa_platform_api::window::management::paste_x11_snippet(
        &target,
        &ClipboardContent::text(snippet),
    )
    .expect("paste dispatch");
    assert!(
        matches!(outcome, WindowOutcome::Unverified { .. }),
        "dispatch must not be reported as verified insertion: {outcome:?}"
    );
    wait_for_file(&output, snippet);

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if read_text().as_deref() == Some("before") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the previous clipboard selection was not restored: {:?}",
            read_text()
        );
        thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(x.active(), Some(id as u32));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires Xvfb plus Openbox; creates a test-owned editor window"]
fn snippet_paste_rejects_non_text_and_closed_targets() {
    let directory = std::env::temp_dir().join(format!("ansa-paste-reject-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("temp dir");
    let output = directory.join("pasted.txt");
    let fixture = editor_fixture(&output, None);
    let (id, pid, _) = target_for(&fixture);
    focus(id);
    let target = ansa_platform_api::window::management::capture_x11_placement_target()
        .expect("capture foreground")
        .expect("editor is a managed target");

    let image = ClipboardContent::image(vec![0x89, b'P', b'N', b'G'], 1, 1);
    let error = ansa_platform_api::window::management::paste_x11_snippet(&target, &image);
    assert!(matches!(
        error,
        Err(ansa_platform_api::window::WindowError::Invalid { .. })
    ));

    drop(fixture);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let gone = matches!(
            ansa_platform_api::window::management::capture_x11_window(id, pid),
            Err(ansa_platform_api::window::WindowError::NotFound { .. }) | Ok(None)
        );
        if gone {
            break;
        }
        assert!(Instant::now() < deadline, "closed target stayed available");
        thread::sleep(Duration::from_millis(50));
    }
    let error = ansa_platform_api::window::management::paste_x11_snippet(
        &target,
        &ClipboardContent::text("ignored"),
    );
    assert!(matches!(
        error,
        Err(ansa_platform_api::window::WindowError::NotFound { .. })
    ));
    let _ = std::fs::remove_dir_all(&directory);
}

#[test]
#[ignore = "requires Xvfb plus Openbox; creates test-owned X11 windows"]
fn reserved_work_area_and_frame_extents_are_consistent() {
    let x = X::open();
    let fixture = spawn("ANSA work area fixture", "ansa-fixture", &[]);
    let (id, _, target) = target_for(&fixture);
    let window = id as u32;
    let work = x.work_area();
    let areas = ansa_platform_api::window::management::x11_work_areas().expect("work areas");
    assert!(
        areas.contains(&work),
        "adapter work area {areas:?} != {work:?}"
    );

    let extents = x.cardinals(window, x.atom("_NET_FRAME_EXTENTS"));
    assert!(
        extents.len() == 4,
        "the window manager must publish frame extents"
    );
    assert_eq!(
        apply(&target, command("left-half").unwrap().operation),
        WindowOutcome::Applied
    );
    let bounds = x.bounds(window);
    assert_close(bounds, region(0, 0, 60, 120).bounds(work, Gaps::default()));
    let geometry = x
        .conn
        .get_geometry(window)
        .expect("geometry")
        .reply()
        .expect("geometry reply");
    let right = extents[1];
    assert_eq!(bounds.width, u32::from(geometry.width) + extents[0] + right);
}
