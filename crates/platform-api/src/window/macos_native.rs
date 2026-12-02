//! Public macOS Accessibility window operations. IDs refer to retained AX
//! window objects; titles, list positions and CGWindow IDs are never targets.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::{c_char, c_void, CStr};
use std::ptr;
use std::time::{Duration, Instant};

use objc2::rc::{autoreleasepool, Retained};
use objc2::{MainThreadMarker, Message};
use objc2_app_kit::{
    NSApplicationActivationOptions, NSApplicationActivationPolicy, NSRunningApplication, NSScreen,
    NSWorkspace,
};

use super::management::{desktop_bounds, DesktopHistory, Operation, Placement, Preferences};
use super::{
    display_containing, WindowAction, WindowBounds, WindowCapabilities, WindowCapability,
    WindowError, WindowInfo, WindowOutcome, WindowState, WorkArea,
};

const ACCESSIBILITY: &str =
    "Allow ANSA in System Settings → Privacy & Security → Accessibility, then try again.";
const MAX_WINDOWS: usize = 256;
const TIMEOUT: f32 = 0.15;
const UTF8: u32 = 0x0800_0100;
const AX_INVALID_ELEMENT: i32 = -25202;

type Cf = *const c_void;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn AXUIElementCreateApplication(pid: i32) -> Cf;
    fn AXUIElementGetTypeID() -> usize;
    fn AXUIElementSetMessagingTimeout(element: Cf, timeout: f32) -> i32;
    fn AXUIElementCopyAttributeValue(element: Cf, name: Cf, out: *mut Cf) -> i32;
    fn AXUIElementCopyParameterizedAttributeValue(
        element: Cf,
        name: Cf,
        parameter: Cf,
        out: *mut Cf,
    ) -> i32;
    fn AXUIElementGetAttributeValueCount(element: Cf, name: Cf, count: *mut isize) -> i32;
    fn AXUIElementCopyAttributeValues(
        element: Cf,
        name: Cf,
        first: isize,
        count: isize,
        out: *mut Cf,
    ) -> i32;
    fn AXUIElementIsAttributeSettable(element: Cf, name: Cf, out: *mut u8) -> i32;
    fn AXUIElementSetAttributeValue(element: Cf, name: Cf, value: Cf) -> i32;
    fn AXUIElementPerformAction(element: Cf, action: Cf) -> i32;
    fn AXValueGetTypeID() -> usize;
    fn AXValueGetValue(value: Cf, kind: u32, out: *mut c_void) -> u8;
    fn AXValueCreate(kind: u32, value: *const c_void) -> Cf;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRetain(value: Cf) -> Cf;
    fn CFRelease(value: Cf);
    fn CFEqual(a: Cf, b: Cf) -> u8;
    fn CFGetTypeID(value: Cf) -> usize;
    fn CFArrayGetCount(value: Cf) -> isize;
    fn CFArrayGetTypeID() -> usize;
    fn CFArrayGetValueAtIndex(value: Cf, index: isize) -> Cf;
    fn CFStringCreateWithCString(allocator: Cf, string: *const c_char, encoding: u32) -> Cf;
    fn CFStringGetTypeID() -> usize;
    fn CFStringGetCString(value: Cf, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
    fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(value: Cf) -> u8;
    static kCFBooleanTrue: Cf;
    static kCFBooleanFalse: Cf;
}

/// Owns a +1 CF reference. AX elements remain on this thread; only opaque
/// integer IDs escape the registry.
struct Owned(Cf);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: all constructors accept a created/copied/retained object.
        unsafe { CFRelease(self.0) };
    }
}

impl Owned {
    fn new(value: Cf) -> Option<Self> {
        (!value.is_null()).then(|| Self(value))
    }

    fn retain(&self) -> Self {
        // SAFETY: this object is live through the borrow.
        Self(unsafe { CFRetain(self.0) })
    }

    fn same(&self, other: &Self) -> bool {
        // SAFETY: both operands are live CF objects.
        unsafe { CFEqual(self.0, other.0) != 0 }
    }

    fn string(value: &CStr) -> Self {
        // SAFETY: static AX names are NUL-terminated UTF-8.
        Self::new(unsafe { CFStringCreateWithCString(ptr::null(), value.as_ptr(), UTF8) })
            .expect("allocate AX attribute name")
    }

    fn attribute(&self, name: &CStr) -> Result<Self, i32> {
        let name = Self::string(name);
        let mut out = ptr::null();
        // SAFETY: element/name are retained; the out-pointer is writable.
        let status = unsafe { AXUIElementCopyAttributeValue(self.0, name.0, &mut out) };
        if status == 0 {
            Self::new(out).ok_or(-25212)
        } else {
            Err(status)
        }
    }

    fn window_attribute(&self, name: &CStr) -> Option<Self> {
        let value = self.attribute(name).ok()?;
        // SAFETY: only AX elements are passed to subsequent AX calls.
        (unsafe { CFGetTypeID(value.0) == AXUIElementGetTypeID() }).then(|| value.bounded())
    }

    fn bounded(self) -> Self {
        // SAFETY: callers verify this object is an AXUIElement.
        let _ = unsafe { AXUIElementSetMessagingTimeout(self.0, TIMEOUT) };
        self
    }

    fn text(&self, name: &CStr) -> Option<String> {
        let value = self.attribute(name).ok()?;
        let mut output = [0u8; 2048];
        // SAFETY: inspect CF type before the string-specific call.
        let copied = unsafe {
            CFGetTypeID(value.0) == CFStringGetTypeID()
                && CFStringGetCString(
                    value.0,
                    output.as_mut_ptr().cast(),
                    output.len() as isize,
                    UTF8,
                ) != 0
        };
        copied.then(|| {
            let end = output
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(output.len());
            String::from_utf8_lossy(&output[..end]).into_owned()
        })
    }

    fn flag(&self, name: &CStr) -> Option<bool> {
        let value = self.attribute(name).ok()?;
        // SAFETY: verify type before reading the Boolean.
        unsafe {
            (CFGetTypeID(value.0) == CFBooleanGetTypeID()).then(|| CFBooleanGetValue(value.0) != 0)
        }
    }

    fn settable(&self, name: &CStr) -> bool {
        let name = Self::string(name);
        let mut settable = 0;
        // SAFETY: checked AX element and writable Boolean out-parameter.
        unsafe {
            AXUIElementIsAttributeSettable(self.0, name.0, &mut settable) == 0 && settable != 0
        }
    }

    fn set(&self, name: &CStr, value: Cf) -> Result<(), WindowError> {
        let name = Self::string(name);
        // SAFETY: callers pass a live CF value of the attribute's native type.
        ax_result(unsafe { AXUIElementSetAttributeValue(self.0, name.0, value) })
    }

    fn set_flag(&self, name: &CStr, value: bool) -> Result<(), WindowError> {
        // SAFETY: these two immortal CFBoolean objects are defined by CoreFoundation.
        self.set(name, unsafe {
            if value {
                kCFBooleanTrue
            } else {
                kCFBooleanFalse
            }
        })
    }

    fn action(&self, action: &CStr) -> Result<(), WindowError> {
        let action = Self::string(action);
        // SAFETY: live AX element and action name, no out-pointer.
        ax_result(unsafe { AXUIElementPerformAction(self.0, action.0) })
    }

    fn pair(&self, name: &CStr, kind: u32) -> Option<Pair> {
        let value = self.attribute(name).ok()?;
        let mut output = Pair { x: 0.0, y: 0.0 };
        // SAFETY: validate AXValue type. CGPoint and CGSize have two CGFloat
        // fields on supported macOS targets. AXValueGetValue checks the kind.
        let copied = unsafe {
            CFGetTypeID(value.0) == AXValueGetTypeID()
                && AXValueGetValue(value.0, kind, (&mut output as *mut Pair).cast()) != 0
        };
        (copied && output.x.is_finite() && output.y.is_finite()).then_some(output)
    }

    fn set_pair(&self, name: &CStr, kind: u32, value: Pair) -> Result<(), WindowError> {
        // SAFETY: Pair matches the requested CGPoint or CGSize layout.
        let value = Self::new(unsafe { AXValueCreate(kind, (&value as *const Pair).cast()) })
            .ok_or_else(|| platform_error("could not box window geometry"))?;
        self.set(name, value.0)
    }

    fn bounds(&self) -> Option<WindowBounds> {
        let position = self.pair(c"AXPosition", POSITION)?;
        let size = self.pair(c"AXSize", SIZE)?;
        rect(position.x, position.y, size.x, size.y)
    }
}

#[repr(C)]
struct Pair {
    x: f64,
    y: f64,
}
const POSITION: u32 = 1;
const SIZE: u32 = 2;
const RANGE: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq)]
struct TextRange {
    location: isize,
    length: isize,
}

struct EditorTarget {
    window: u64,
    element: Owned,
    selection: TextRange,
}

thread_local! {
    static EDITOR: RefCell<Option<EditorTarget>> = const { RefCell::new(None) };
}

impl Owned {
    fn selected_range(&self) -> Option<TextRange> {
        let value = self.attribute(c"AXSelectedTextRange").ok()?;
        let mut range = TextRange {
            location: 0,
            length: 0,
        };
        // SAFETY: The tag requires a writable CFRange, which has two CFIndex fields.
        let valid = unsafe {
            CFGetTypeID(value.0) == AXValueGetTypeID()
                && AXValueGetValue(value.0, RANGE, (&mut range as *mut TextRange).cast()) != 0
        };
        (valid && range.location >= 0 && range.length >= 0).then_some(range)
    }

    fn range_matches(&self, range: TextRange, expected: &Owned) -> bool {
        // SAFETY: range is a CFRange and stays live during AXValueCreate.
        let Some(value) =
            Owned::new(unsafe { AXValueCreate(RANGE, (&range as *const TextRange).cast()) })
        else {
            return false;
        };
        let name = Owned::string(c"AXStringForRange");
        let mut out = ptr::null();
        // SAFETY: live element, name, AXValue, and writable out-pointer.
        let status = unsafe {
            AXUIElementCopyParameterizedAttributeValue(self.0, name.0, value.0, &mut out)
        };
        status == 0 && Owned::new(out).is_some_and(|actual| actual.same(expected))
    }
}

struct Target {
    id: u64,
    pid: i32,
    running: Retained<NSRunningApplication>,
    element: Owned,
}

struct Targets {
    next: u64,
    entries: VecDeque<Target>,
    history: DesktopHistory<u64, WindowState>,
}

thread_local! {
    static TARGETS: RefCell<Targets> = const { RefCell::new(Targets {
        next: 1, entries: VecDeque::new(), history: DesktopHistory::new(),
    }) };
}

fn intern(running: &NSRunningApplication, element: &Owned) -> u64 {
    let pid = running.processIdentifier();
    TARGETS.with(|targets| {
        let mut targets = targets.borrow_mut();
        if let Some(index) = targets.entries.iter().position(|entry| {
            entry.pid == pid && !entry.running.isTerminated() && entry.element.same(element)
        }) {
            let entry = targets.entries.remove(index).expect("known index");
            let id = entry.id;
            targets.entries.push_back(entry);
            return id;
        }
        if targets.entries.len() == MAX_WINDOWS * 2 {
            if let Some(old) = targets.entries.pop_front() {
                targets.history.forget(&old.id);
            }
        }
        let id = targets.next;
        targets.next = id.checked_add(1).expect("window identity exhausted");
        targets.entries.push_back(Target {
            id,
            pid,
            running: running.retain(),
            element: element.retain(),
        });
        id
    })
}

fn lookup(id: u64) -> Result<(i32, Owned, Owned), WindowError> {
    let (pid, window) = TARGETS
        .with(|targets| {
            targets
                .borrow()
                .entries
                .iter()
                .find(|entry| entry.id == id && !entry.running.isTerminated())
                .map(|entry| (entry.pid, entry.element.retain()))
        })
        .ok_or(WindowError::NotFound { id })?;
    let app = application(pid).ok_or(WindowError::NotFound { id })?;
    if !windows(&app).iter().any(|current| current.same(&window)) {
        return Err(WindowError::NotFound { id });
    }
    Ok((pid, app, window))
}

fn application(pid: i32) -> Option<Owned> {
    if pid <= 0 || pid as u32 == std::process::id() {
        return None;
    }
    // SAFETY: create a retained, typed Accessibility application element.
    let app = Owned::new(unsafe { AXUIElementCreateApplication(pid) })?;
    // SAFETY: timeout affects messaging to this application, not OS permissions.
    (unsafe { AXUIElementSetMessagingTimeout(app.0, TIMEOUT) } == 0).then_some(app)
}

fn windows(app: &Owned) -> Vec<Owned> {
    let name = Owned::string(c"AXWindows");
    let mut array = ptr::null();
    // SAFETY: bounded copy of the AXWindows range; retain each returned AX element
    // while the owning array is still live.
    unsafe {
        let mut count = 0;
        if AXUIElementGetAttributeValueCount(app.0, name.0, &mut count) != 0
            || count <= 0
            || AXUIElementCopyAttributeValues(
                app.0,
                name.0,
                0,
                count.min(MAX_WINDOWS as isize),
                &mut array,
            ) != 0
        {
            return Vec::new();
        }
        let Some(array) = Owned::new(array) else {
            return Vec::new();
        };
        if CFGetTypeID(array.0) != CFArrayGetTypeID() {
            return Vec::new();
        }
        (0..CFArrayGetCount(array.0).clamp(0, MAX_WINDOWS as isize))
            .filter_map(|index| {
                let element = CFArrayGetValueAtIndex(array.0, index);
                if element.is_null() || CFGetTypeID(element) != AXUIElementGetTypeID() {
                    return None;
                }
                Owned::new(CFRetain(element)).map(Owned::bounded)
            })
            .collect()
    }
}

fn require_accessibility() -> Result<(), WindowError> {
    // SAFETY: this query is non-prompting and takes no arguments.
    if unsafe { AXIsProcessTrusted() } == 0 {
        return Err(WindowError::Denied {
            reason: ACCESSIBILITY.into(),
        });
    }
    Ok(())
}

fn ax_result(status: i32) -> Result<(), WindowError> {
    match status {
        0 => Ok(()),
        -25211 => Err(WindowError::Denied {
            reason: ACCESSIBILITY.into(),
        }),
        -25205 | -25206 | -25208 | -25212 => Err(WindowError::Unsupported {
            reason: "the application does not expose this Accessibility operation".into(),
        }),
        _ => Err(platform_error(&format!(
            "macOS Accessibility did not complete the request ({status})"
        ))),
    }
}

fn platform_error(reason: &str) -> WindowError {
    WindowError::Platform {
        reason: reason.into(),
    }
}

fn eligible(window: &Owned) -> bool {
    window.text(c"AXRole").as_deref() == Some("AXWindow")
        && window
            .text(c"AXSubrole")
            .as_deref()
            .is_none_or(|role| matches!(role, "AXStandardWindow" | "AXDialog" | "AXUnknown"))
}

pub(super) fn capabilities() -> WindowCapabilities {
    let capability = if require_accessibility().is_ok() {
        WindowCapability::Degraded {
            reason: "applications can restrict Accessibility actions and geometry".into(),
        }
    } else {
        WindowCapability::PermissionRequired {
            reason: ACCESSIBILITY.into(),
        }
    };
    WindowCapabilities {
        enumerate: capability.clone(),
        focus: capability.clone(),
        move_resize: capability,
        displays: if work_areas().is_empty() {
            WindowCapability::TemporarilyUnavailable {
                reason: "display work areas need the AppKit main thread".into(),
            }
        } else {
            WindowCapability::Available
        },
    }
}

pub fn capture_macos_placement_target() -> Result<Option<u64>, WindowError> {
    EDITOR.with(|editor| editor.replace(None));
    capture_macos_target(true)
}

pub fn capture_macos_window_target() -> Result<Option<u64>, WindowError> {
    capture_macos_target(false)
}

fn capture_macos_target(capture_editor: bool) -> Result<Option<u64>, WindowError> {
    require_accessibility()?;
    autoreleasepool(|_| {
        let workspace = NSWorkspace::sharedWorkspace();
        let Some(running) = workspace.frontmostApplication() else {
            return Ok(None);
        };
        if running.activationPolicy() != NSApplicationActivationPolicy::Regular {
            return Ok(None);
        }
        let pid = running.processIdentifier();
        let Some(app) = application(pid) else {
            return Ok(None);
        };
        let Some(window) = app.window_attribute(c"AXFocusedWindow").filter(eligible) else {
            return Ok(None);
        };
        if workspace
            .frontmostApplication()
            .is_some_and(|front| front.processIdentifier() == pid)
        {
            let id = intern(&running, &window);
            if let Some(element) = capture_editor
                .then(|| {
                    app.window_attribute(c"AXFocusedUIElement")
                        .filter(|element| {
                            matches!(
                                element.text(c"AXRole").as_deref(),
                                Some("AXTextField" | "AXTextArea" | "AXComboBox")
                            )
                        })
                })
                .flatten()
                .filter(|element| {
                    element.text(c"AXSubrole").as_deref() != Some("AXSecureTextField")
                })
            {
                if let Some(selection) = element.selected_range() {
                    EDITOR.with(|editor| {
                        editor.replace(Some(EditorTarget {
                            window: id,
                            element,
                            selection,
                        }))
                    });
                }
            }
            Ok(Some(id))
        } else {
            Ok(None)
        }
    })
}

pub fn macos_command_ids() -> Result<Vec<&'static str>, WindowError> {
    require_accessibility()?;
    Ok(super::management::COMMANDS
        .iter()
        .chain(super::management::UNIX_COMMANDS)
        .filter(|definition| {
            use Operation::*;
            matches!(
                definition.operation,
                Maximize
                    | Minimize
                    | Restore
                    | Undo
                    | ToggleMaximize
                    | Close
                    | ToggleFullscreen
                    | DisplayStep(_)
            ) || definition.operation.is_basic_placement()
        })
        .map(|definition| definition.id)
        .collect())
}

/// Replace only the selection captured before summon in an AX-editable control.
/// No system clipboard or synthetic keyboard events are involved.
pub fn insert_macos_selected_text(id: u64, text: &str) -> Result<WindowOutcome, WindowError> {
    require_accessibility()?;
    let value = std::ffi::CString::new(text).map_err(|_| WindowError::Invalid {
        reason: "the snippet contains an embedded NUL character".into(),
    })?;
    autoreleasepool(|_| {
        let Some(target) = EDITOR
            .with(|editor| editor.borrow_mut().take())
            .filter(|target| target.window == id)
        else {
            return Ok(WindowOutcome::Unsupported {
                reason:
                    "the original control did not expose an editable selection; use Copy Snippet"
                        .into(),
            });
        };
        let (pid, app, window) = lookup(id)?;
        let restored = focus(pid, &app, &window)?;
        if restored != WindowOutcome::Applied {
            return Ok(WindowOutcome::Denied {
                reason: "the original window could not be focused; use Copy Snippet".into(),
            });
        }
        let still_focused = || {
            app.window_attribute(c"AXFocusedUIElement")
                .is_some_and(|element| element.same(&target.element))
        };
        let text_value = Owned::string(&value);
        if !target.element.settable(c"AXSelectedText")
            || !still_focused()
            || target.element.selected_range() != Some(target.selection)
            || !NSWorkspace::sharedWorkspace()
                .frontmostApplication()
                .is_some_and(|running| running.processIdentifier() == pid)
        {
            return Ok(WindowOutcome::Denied { reason: "the focused control or selection changed, or does not allow insertion; use Copy Snippet".into() });
        }
        target.element.set(c"AXSelectedText", text_value.0)?;
        let range = TextRange {
            location: target.selection.location,
            length: text.encode_utf16().count() as isize,
        };
        let caret = range
            .location
            .checked_add(range.length)
            .map(|location| TextRange {
                location,
                length: 0,
            });
        if caret != Some(target.selection)
            && target.element.selected_range() == caret
            && target.element.range_matches(range, &text_value)
        {
            Ok(WindowOutcome::Applied)
        } else {
            Ok(WindowOutcome::Unverified { reason: "Accessibility accepted the selected-text request but did not confirm its result".into() })
        }
    })
}

pub(super) fn list() -> Result<Vec<WindowInfo>, WindowError> {
    require_accessibility()?;
    autoreleasepool(|_| {
        let workspace = NSWorkspace::sharedWorkspace();
        let front = workspace
            .frontmostApplication()
            .map(|app| app.processIdentifier());
        let apps = workspace.runningApplications();
        let areas = work_areas();
        let mut rows = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(2);
        for index in 0..apps.count().min(MAX_WINDOWS) {
            let running = apps.objectAtIndex(index);
            if running.activationPolicy() != NSApplicationActivationPolicy::Regular {
                continue;
            }
            let pid = running.processIdentifier();
            let Some(app) = application(pid) else {
                continue;
            };
            let focus = if front == Some(pid) {
                app.window_attribute(c"AXFocusedWindow")
            } else {
                None
            };
            let name = running
                .localizedName()
                .map(|value| value.to_string())
                .unwrap_or_default();
            for window in windows(&app) {
                if Instant::now() >= deadline || rows.len() >= MAX_WINDOWS {
                    break;
                }
                if !eligible(&window) {
                    continue;
                }
                let Some(frame) = window.bounds() else {
                    continue;
                };
                rows.push(WindowInfo::new(
                    intern(&running, &window),
                    window.text(c"AXTitle").unwrap_or_default(),
                    &name,
                    pid as u32,
                    frame,
                    focus.as_ref().is_some_and(|element| element.same(&window)),
                    display_containing(frame, &areas).map(|index| index as u32),
                    state(&window),
                ));
            }
            if Instant::now() >= deadline || rows.len() >= MAX_WINDOWS {
                break;
            }
        }
        rows.sort_by_key(|row| !row.focused);
        Ok(rows)
    })
}

pub(super) fn perform(id: u64, action: WindowAction) -> Result<WindowOutcome, WindowError> {
    let operation = match action {
        WindowAction::Focus => Operation::Focus,
        WindowAction::Minimize => Operation::Minimize,
        WindowAction::Maximize => Operation::Maximize,
        WindowAction::Restore => Operation::Restore,
        WindowAction::NextDisplay => Operation::DisplayStep(1),
        WindowAction::PreviousDisplay => Operation::DisplayStep(-1),
        other => {
            super::management::command(other.label())
                .expect("stable layout command")
                .operation
        }
    };
    apply_macos_placement(id, operation, Preferences::default())
}

pub fn apply_macos_placement(
    id: u64,
    operation: Operation,
    preferences: Preferences,
) -> Result<WindowOutcome, WindowError> {
    require_accessibility()?;
    autoreleasepool(|_| {
        let (pid, app, window) = lookup(id)?;
        match operation {
            Operation::Focus => return focus(pid, &app, &window),
            Operation::Close => {
                let button =
                    window
                        .window_attribute(c"AXCloseButton")
                        .ok_or(WindowError::Unsupported {
                            reason: "the window does not expose a close button".into(),
                        })?;
                button.action(c"AXPress")?;
                return Ok(observe(
                    "close requested; the app may be waiting for confirmation",
                    || matches!(window.attribute(c"AXRole"), Err(AX_INVALID_ELEMENT)),
                ));
            }
            Operation::Minimize => return set_flag(&window, c"AXMinimized", true),
            Operation::Restore if window.flag(c"AXMinimized") == Some(true) => {
                return set_flag(&window, c"AXMinimized", false)
            }
            Operation::Restore if window.flag(c"AXFullScreen") == Some(true) => {
                return set_flag(&window, c"AXFullScreen", false)
            }
            _ => {}
        }
        let areas = work_areas();
        let prior = placement(&window, &areas)?;
        let original = TARGETS.with(|targets| targets.borrow().history.original(&id, prior));
        let toggle_restore =
            operation == Operation::ToggleMaximize && prior.frame == prior.work.bounds();
        if operation == Operation::Undo || operation == Operation::Restore || toggle_restore {
            let Some(original) = original else {
                return Ok(WindowOutcome::Denied {
                    reason: "no unchanged ANSA placement to restore".into(),
                });
            };
            if original.state == WindowState::Fullscreen {
                let outcome = set_flag(&window, c"AXFullScreen", true)?;
                if outcome == WindowOutcome::Applied {
                    TARGETS.with(|targets| targets.borrow_mut().history.forget(&id));
                }
                return Ok(outcome);
            }
            if prior.state == WindowState::Fullscreen {
                let outcome = set_flag(&window, c"AXFullScreen", false)?;
                if outcome != WindowOutcome::Applied {
                    return Ok(outcome);
                }
            }
            let bounds = if areas.contains(&original.work) {
                original.frame
            } else {
                original.frame.clamped_to(prior.work)
            };
            let outcome = place(
                &window,
                window
                    .bounds()
                    .ok_or_else(|| platform_error("window bounds are unavailable"))?,
                bounds,
            )?;
            if outcome == WindowOutcome::Applied {
                TARGETS.with(|targets| targets.borrow_mut().history.forget(&id));
            }
            return Ok(outcome);
        }
        let cycle = TARGETS.with(|targets| targets.borrow().history.cycle(&id, prior, operation));
        let result = if operation == Operation::ToggleFullscreen {
            let full = window
                .flag(c"AXFullScreen")
                .ok_or(WindowError::Unsupported {
                    reason: "the application does not expose native fullscreen".into(),
                })?;
            set_flag(&window, c"AXFullScreen", !full)
        } else {
            if matches!(
                prior.state,
                WindowState::Fullscreen | WindowState::Minimized
            ) {
                return Ok(WindowOutcome::Denied {
                    reason: "exit fullscreen or restore the minimized window before moving it"
                        .into(),
                });
            }
            let bounds = match operation {
                Operation::Maximize | Operation::ToggleMaximize => Some(prior.work.bounds()),
                Operation::TileOnDisplay {
                    work,
                    maximize: true,
                    ..
                } if areas.contains(&work) => Some(work.bounds()),
                _ => desktop_bounds(
                    operation,
                    prior.frame,
                    prior.work,
                    &areas,
                    preferences,
                    cycle,
                ),
            }
            .ok_or(WindowError::Unsupported {
                reason: "no suitable layout or display is available".into(),
            })?;
            place(&window, prior.frame, bounds)
        };
        if let Ok(after) = placement(&window, &areas) {
            TARGETS.with(|targets| {
                targets
                    .borrow_mut()
                    .history
                    .record(id, prior, after, operation, cycle)
            });
        }
        result
    })
}

fn state(window: &Owned) -> WindowState {
    if window.flag(c"AXMinimized") == Some(true) {
        WindowState::Minimized
    } else if window.flag(c"AXFullScreen") == Some(true) {
        WindowState::Fullscreen
    } else {
        WindowState::Normal
    }
}

fn placement(window: &Owned, areas: &[WorkArea]) -> Result<Placement<WindowState>, WindowError> {
    let frame = window
        .bounds()
        .ok_or_else(|| platform_error("window geometry is unavailable"))?;
    let work = display_containing(frame, areas)
        .and_then(|index| areas.get(index))
        .or_else(|| areas.first())
        .copied()
        .ok_or_else(|| platform_error("no usable display work area"))?;
    Ok(Placement {
        frame,
        work,
        state: state(window),
    })
}

fn set_flag(window: &Owned, name: &CStr, value: bool) -> Result<WindowOutcome, WindowError> {
    if window.flag(name) == Some(value) {
        return Ok(WindowOutcome::Applied);
    }
    if !window.settable(name) {
        return Ok(WindowOutcome::Unsupported {
            reason: "the application's window state is read-only".into(),
        });
    }
    window.set_flag(name, value)?;
    Ok(observe(
        "the app did not confirm its requested window state",
        || window.flag(name) == Some(value),
    ))
}

#[allow(deprecated)] // The compatibility option is ignored on newer macOS.
fn focus(pid: i32, app: &Owned, window: &Owned) -> Result<WindowOutcome, WindowError> {
    if window.flag(c"AXMinimized") == Some(true) {
        let restored = set_flag(window, c"AXMinimized", false)?;
        if restored != WindowOutcome::Applied {
            return Ok(restored);
        }
    }
    let running = NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .ok_or_else(|| platform_error("the application is no longer running"))?;
    window.action(c"AXRaise")?;
    let _ = running.activateWithOptions(NSApplicationActivationOptions::ActivateIgnoringOtherApps);
    if window.settable(c"AXMain") {
        let _ = window.set_flag(c"AXMain", true);
    }
    Ok(observe(
        "the application did not focus the selected window",
        || {
            running.isActive()
                && app
                    .window_attribute(c"AXFocusedWindow")
                    .is_some_and(|focused| focused.same(window))
        },
    ))
}

fn place(
    window: &Owned,
    before: WindowBounds,
    bounds: WindowBounds,
) -> Result<WindowOutcome, WindowError> {
    let move_window = before.x != bounds.x || before.y != bounds.y;
    let resize_window = before.width != bounds.width || before.height != bounds.height;
    if move_window && !window.settable(c"AXPosition")
        || resize_window && !window.settable(c"AXSize")
    {
        return Ok(WindowOutcome::Denied {
            reason: "the application does not allow this move or resize".into(),
        });
    }
    if resize_window {
        window.set_pair(
            c"AXSize",
            SIZE,
            Pair {
                x: f64::from(bounds.width),
                y: f64::from(bounds.height),
            },
        )?;
    }
    if move_window {
        window.set_pair(
            c"AXPosition",
            POSITION,
            Pair {
                x: f64::from(bounds.x),
                y: f64::from(bounds.y),
            },
        )?;
    }
    Ok(observe(
        "the application adjusted or declined the requested geometry",
        || {
            window.bounds().is_some_and(|actual| {
                actual.x.abs_diff(bounds.x) <= 2
                    && actual.y.abs_diff(bounds.y) <= 2
                    && actual.width.abs_diff(bounds.width) <= 2
                    && actual.height.abs_diff(bounds.height) <= 2
            })
        },
    ))
}

fn observe(reason: &str, mut check: impl FnMut() -> bool) -> WindowOutcome {
    for attempt in 0..=4 {
        if attempt != 0 {
            std::thread::sleep(Duration::from_millis(30));
        }
        if check() {
            return WindowOutcome::Applied;
        }
    }
    WindowOutcome::Unverified {
        reason: reason.into(),
    }
}

pub fn work_areas() -> Vec<WorkArea> {
    let Some(marker) = MainThreadMarker::new() else {
        return Vec::new();
    };
    let screens = NSScreen::screens(marker);
    if screens.count() == 0 {
        return Vec::new();
    }
    // NSScreen.screens[0] is the primary display. mainScreen can change with
    // keyboard focus. AX uses a top-left origin in logical points.
    let height = screens.objectAtIndex(0).frame().size.height;
    let mut areas = (0..screens.count().min(32))
        .filter_map(|index| {
            let visible = screens.objectAtIndex(index).visibleFrame();
            rect(
                visible.origin.x,
                height - visible.origin.y - visible.size.height,
                visible.size.width,
                visible.size.height,
            )
            .map(WorkArea::from_bounds)
        })
        .collect::<Vec<_>>();
    areas.sort_by_key(|area| (area.x, area.y, area.width, area.height));
    areas
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> Option<WindowBounds> {
    if ![x, y, width, height].iter().all(|value| value.is_finite())
        || width < 1.0
        || height < 1.0
        || width > f64::from(u32::MAX)
        || height > f64::from(u32::MAX)
    {
        return None;
    }
    Some(WindowBounds::new(
        x.round() as i32,
        y.round() as i32,
        width.round() as u32,
        height.round() as u32,
    ))
}
