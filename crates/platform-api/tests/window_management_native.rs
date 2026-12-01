//! Opt-in test against a real out-of-process window on an interactive desktop.
#![cfg(windows)]

use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ansa_platform_api::window::management::{
    apply, capture_foreground, capture_placement, capture_window, command, target_id, Gaps,
    Operation, Preferences, Target,
};
use ansa_platform_api::window::{list_windows, WindowOutcome};

struct Fixture(Child);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn fixture(fixed_size: bool) -> (Fixture, String) {
    let title = format!("ANSA geometry test {} {fixed_size}", std::process::id());
    let style = if fixed_size { "FixedDialog" } else { "Sizable" };
    let script = format!(
        "Add-Type -AssemblyName System.Windows.Forms; \
         $form = New-Object System.Windows.Forms.Form; \
         $form.Text = '{title}'; $form.FormBorderStyle = '{style}'; \
         $form.Width = 540; $form.Height = 380; \
         [void]$form.ShowDialog()"
    );
    let child = Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-STA", "-Command", &script])
        .stdout(Stdio::null())
        .spawn()
        .expect("start the test-owned WinForms process");
    (Fixture(child), title)
}

#[test]
#[ignore = "requires a real Windows desktop; creates and moves two test-owned windows"]
fn checked_native_placement_cycle_restore_and_close() {
    let (mut child, title) = fixture(false);
    let start = Instant::now();
    let (id, target) = loop {
        if let Some(window) = list_windows()
            .unwrap()
            .into_iter()
            .find(|row| row.pid == child.0.id() && row.title == title)
        {
            if let Some(target) = capture_window(window.id, window.pid) {
                break (window.id, target);
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "fixture did not appear"
        );
        thread::sleep(Duration::from_millis(50));
    };
    let (original, work, _) = capture_placement(&target).unwrap();
    let half = command("left-half").unwrap().operation;
    let preferences = Preferences {
        cycle_fractions: true,
        ..Preferences::default()
    };
    for expected in ["left-half", "first-two-thirds", "first-third", "left-half"] {
        assert_eq!(
            apply(&target, half, preferences).unwrap(),
            WindowOutcome::Applied
        );
        let Operation::Tile(region) = command(expected).unwrap().operation else {
            unreachable!()
        };
        let (actual, _, _) = capture_placement(&target).unwrap();
        let expected = region.bounds(work, Gaps::default());
        assert!(actual.x.abs_diff(expected.x) <= 2);
        assert!(actual.y.abs_diff(expected.y) <= 2);
        assert!(actual.width.abs_diff(expected.width) <= 2);
        assert!(actual.height.abs_diff(expected.height) <= 2);
    }
    assert_eq!(
        apply(&target, Operation::Undo, preferences).unwrap(),
        WindowOutcome::Applied
    );
    assert_eq!(capture_placement(&target).unwrap().0, original);

    assert_eq!(
        apply(&target, Operation::Maximize, preferences).unwrap(),
        WindowOutcome::Applied
    );
    assert!(capture_placement(&target).unwrap().2);
    assert_eq!(
        apply(&target, Operation::Undo, preferences).unwrap(),
        WindowOutcome::Applied
    );
    assert_eq!(capture_placement(&target).unwrap().0, original);

    assert_eq!(
        apply(&target, Operation::Minimize, preferences).unwrap(),
        WindowOutcome::Applied
    );
    let windows = list_windows().unwrap();
    assert!(windows
        .iter()
        .any(|row| row.id == id && row.state.label() == "minimized"));
    assert_eq!(
        apply(&target, Operation::Restore, preferences).unwrap(),
        WindowOutcome::Applied
    );
    assert!(matches!(
        apply(&target, Operation::Close, preferences),
        Ok(WindowOutcome::Unverified { .. })
    ));
    let start = Instant::now();
    while child.0.try_wait().unwrap().is_none() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "WM_CLOSE did not close the fixture"
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert!(capture_placement(&target).is_err());
    assert!(apply(&target, half, preferences).is_err());

    let (child, title) = fixture(true);
    let start = Instant::now();
    let target = loop {
        if let Some(window) = list_windows()
            .unwrap()
            .into_iter()
            .find(|row| row.pid == child.0.id() && row.title == title)
        {
            if let Some(target) = capture_window(window.id, window.pid) {
                break target;
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "fixed fixture did not appear"
        );
        thread::sleep(Duration::from_millis(50));
    };
    let old = capture_placement(&target).unwrap().0;
    assert!(matches!(
        apply(&target, half, preferences),
        Ok(WindowOutcome::Denied { .. })
    ));
    assert_eq!(capture_placement(&target).unwrap().0, old);
    assert_eq!(
        apply(&target, command("center").unwrap().operation, preferences).unwrap(),
        WindowOutcome::Applied
    );
    let new = capture_placement(&target).unwrap().0;
    assert_eq!((new.width, new.height), (old.width, old.height));
}

struct InboxWindow(Target);

impl Drop for InboxWindow {
    fn drop(&mut self) {
        let _ = apply(&self.0, Operation::Close, Preferences::default());
    }
}

#[allow(clippy::zombie_processes)] // Windows releases the process handle on drop.
fn open_inbox_app(executable: &str, title: &str) -> InboxWindow {
    let matches =
        |row: &ansa_platform_api::window::WindowInfo| row.title.to_lowercase().contains(title);
    assert!(
        !list_windows().unwrap().iter().any(matches),
        "close existing {title} windows before the opt-in probe"
    );
    let system_root = std::env::var_os("SystemRoot").unwrap();
    Command::new(
        std::path::PathBuf::from(system_root)
            .join("System32")
            .join(executable),
    )
    .spawn()
    .expect("launch the Windows inbox application");
    let start = Instant::now();
    loop {
        if let Some(window) = list_windows().unwrap().iter().find(|row| matches(row)) {
            if let Some(target) = capture_window(window.id, window.pid) {
                return InboxWindow(target);
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{title} did not appear"
        );
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
#[ignore = "launches Notepad and Calculator on the interactive desktop; close their existing windows first"]
fn checked_inbox_apps() {
    let preferences = Preferences::default();
    let notepad = open_inbox_app("notepad.exe", "notepad");
    let original = capture_placement(&notepad.0).unwrap().0;
    let captured = focus_or_explicit(&notepad, "Notepad");
    assert_eq!(
        apply(
            &captured,
            command("left-half").unwrap().operation,
            preferences
        )
        .unwrap(),
        WindowOutcome::Applied
    );

    let calculator = open_inbox_app("calc.exe", "calculator");
    let captured = focus_or_explicit(&calculator, "Calculator");
    let outcome = apply(
        &captured,
        command("right-half").unwrap().operation,
        preferences,
    )
    .unwrap();
    assert!(
        matches!(
            outcome,
            WindowOutcome::Applied | WindowOutcome::Unverified { .. }
        ),
        "{outcome}"
    );
    println!("Calculator right half: {outcome}");

    assert_eq!(
        apply(&notepad.0, Operation::Undo, preferences).unwrap(),
        WindowOutcome::Applied
    );
    assert_eq!(capture_placement(&notepad.0).unwrap().0, original);
}

fn focus_or_explicit(app: &InboxWindow, label: &str) -> Target {
    let focus = apply(&app.0, Operation::Focus, Preferences::default()).unwrap();
    if focus == WindowOutcome::Applied {
        let foreground = capture_foreground().expect("capture the verified foreground");
        assert_eq!(target_id(&foreground), target_id(&app.0));
        foreground
    } else {
        println!("{label}: {focus}; testing the explicit captured window instead");
        app.0.clone()
    }
}
