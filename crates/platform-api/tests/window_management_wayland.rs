//! Opt-in Wayland window fixtures against a nested headless Sway session.
//!
//! The Sway IPC route runs with `SWAYSOCK` set. The generic Wayland route runs
//! with `SWAYSOCK` unset and uses `wlr-foreign-toplevel-management`. Both spawn
//! a real `foot` client; nothing is mocked. Run through
//! `scripts/linux/test-wayland.sh`.

#![cfg(target_os = "linux")]

use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ansa_platform_api::window::{
    list_windows, perform_window_action, WindowAction, WindowInfo, WindowOutcome,
};

struct Fixture(Child);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn spawn_client(title: &str) -> Fixture {
    let child = Command::new("foot")
        .args(["-T", title, "-a", "ansa-fixture"])
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .expect("start the foot Wayland client");
    Fixture(child)
}

fn rows_for(title: &str) -> Vec<WindowInfo> {
    list_windows()
        .expect("enumerate Wayland windows")
        .into_iter()
        .filter(|row| row.title == title)
        .collect()
}

fn wait_for_rows(title: &str) -> Vec<WindowInfo> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let rows = rows_for(title);
        if !rows.is_empty() {
            return rows;
        }
        assert!(
            Instant::now() < deadline,
            "the Wayland client did not appear in the window list"
        );
        thread::sleep(Duration::from_millis(100));
    }
}

fn focused(id: u64) -> bool {
    list_windows()
        .expect("enumerate Wayland windows")
        .into_iter()
        .any(|row| row.id == id && row.focused)
}

fn assert_focuses_and_disappears(title: &str) {
    let fixture = spawn_client(title);
    let row = wait_for_rows(title).remove(0);
    assert_eq!(row.app, "ansa-fixture");
    assert_eq!(
        perform_window_action(row.id, WindowAction::Focus).expect("focus request"),
        WindowOutcome::Applied
    );
    assert!(focused(row.id), "focus was not observed in the window list");
    assert!(
        matches!(
            perform_window_action(row.id, WindowAction::LeftHalf),
            Ok(WindowOutcome::Unsupported { .. })
        ),
        "geometry must stay unsupported on this route"
    );

    drop(fixture);
    let deadline = Instant::now() + Duration::from_secs(10);
    while !rows_for(title).is_empty() {
        assert!(Instant::now() < deadline, "the closed client stayed listed");
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
#[ignore = "requires a nested Sway session with SWAYSOCK; spawns foot"]
fn native_sway_ipc_lists_and_focuses() {
    assert!(
        std::env::var_os("SWAYSOCK").is_some(),
        "SWAYSOCK must point at the nested compositor"
    );
    assert_focuses_and_disappears(&format!("ANSA sway fixture {}", std::process::id()));
}

#[test]
#[ignore = "requires a nested Sway session without SWAYSOCK; spawns foot"]
fn native_foreign_toplevel_lists_and_activates() {
    assert!(
        std::env::var_os("SWAYSOCK").is_none(),
        "unset SWAYSOCK to exercise the generic foreign-toplevel route"
    );
    assert_focuses_and_disappears(&format!(
        "ANSA foreign toplevel fixture {}",
        std::process::id()
    ));
}
