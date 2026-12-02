//! Cross-platform window enumeration and actions.
//!
//! Owned by Phase 2 ticket A6. The contract distinguishes capability from an
//! applied action: an OS or window-manager request is not proof that the
//! window manager honoured it.
//!
//! * [`window_capabilities`] reports what this host can attempt.
//! * [`list_windows`] returns bounded, display-safe snapshots.
//! * [`perform_window_action`] reports [`WindowOutcome::Applied`] only when the
//!   platform observed the requested result afterwards. A request that was
//!   accepted but not confirmed is [`WindowOutcome::Unverified`].
//!
//! Windows delegates to `ansa-platform-windows`. macOS uses Accessibility and
//! AppKit. X11 uses EWMH properties and requests. Wayland uses Sway IPC or
//! wlr-foreign-toplevel-management when available, without falling back to X11.
//!
//! The launcher's own process windows are excluded. Window ids are opaque to
//! callers and may not survive a restart or a re-created window.

use std::fmt;
use std::str::FromStr;

pub mod management;

/// Maximum number of characters kept from a window title.
pub const MAX_WINDOW_TITLE_CHARS: usize = 512;
/// Maximum number of characters kept from an application label.
pub const MAX_WINDOW_APP_CHARS: usize = 128;
/// Smallest width used by [`snap_center`] when the work area allows it.
pub const MIN_WINDOW_WIDTH: u32 = 160;
/// Smallest height used by [`snap_center`] when the work area allows it.
pub const MIN_WINDOW_HEIGHT: u32 = 120;

#[cfg(windows)]
#[path = "window/windows_native.rs"]
mod windows_imp;
#[cfg(windows)]
use windows_imp as imp;
#[cfg(target_os = "linux")]
#[path = "window/sway.rs"]
mod sway;
#[cfg(target_os = "linux")]
#[path = "window/wayland_native.rs"]
pub(crate) mod wayland;
#[cfg(target_os = "linux")]
#[path = "window/x11_native.rs"]
pub(crate) mod x11_imp;
#[cfg(target_os = "linux")]
use x11_imp as imp;
#[cfg(target_os = "macos")]
#[path = "window/macos_native.rs"]
mod macos_imp;
#[cfg(target_os = "macos")]
use macos_imp as imp;
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
use unsupported_imp as imp;

#[cfg(any(target_os = "linux", test))]
mod x11_pure;

/// A rectangle in virtual-screen pixels.
///
/// Coordinates may be negative (a monitor left of or above the primary one).
/// Width and height are unsigned because a window with a negative extent is
/// not meaningful.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct WindowBounds {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl WindowBounds {
    /// Creates a rectangle.
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Right edge, saturating at the integer limits.
    pub fn right(self) -> i32 {
        self.x
            .saturating_add(self.width.min(i32::MAX as u32) as i32)
    }

    /// Bottom edge, saturating at the integer limits.
    pub fn bottom(self) -> i32 {
        self.y
            .saturating_add(self.height.min(i32::MAX as u32) as i32)
    }

    /// Returns `true` when either extent is zero.
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Returns `true` when the point is inside the rectangle.
    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }

    /// Centers this rectangle inside `work`, preserving its size where possible.
    pub fn centered_in(self, work: WorkArea) -> Self {
        snap_center(work, self.width, self.height)
    }

    /// Clamps this rectangle entirely inside `work`, shrinking it when needed.
    pub fn clamped_to(self, work: WorkArea) -> Self {
        let width = self.width.min(work.width);
        let height = self.height.min(work.height);
        let max_x = work
            .x
            .saturating_add(work.width.saturating_sub(width).min(i32::MAX as u32) as i32);
        let max_y = work
            .y
            .saturating_add(work.height.saturating_sub(height).min(i32::MAX as u32) as i32);
        Self {
            x: self.x.clamp(work.x, max_x.max(work.x)),
            y: self.y.clamp(work.y, max_y.max(work.y)),
            width,
            height,
        }
    }
}

/// A monitor work area (the desktop rectangle excluding taskbars and docks).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct WorkArea {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width in pixels, at least one.
    pub width: u32,
    /// Height in pixels, at least one.
    pub height: u32,
}

impl WorkArea {
    /// Creates a work area with non-zero extents.
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width: if width == 0 { 1 } else { width },
            height: if height == 0 { 1 } else { height },
        }
    }

    /// Converts a bounds rectangle into a work area.
    pub const fn from_bounds(bounds: WindowBounds) -> Self {
        Self::new(bounds.x, bounds.y, bounds.width, bounds.height)
    }

    /// Converts the work area into bounds.
    pub const fn bounds(self) -> WindowBounds {
        WindowBounds::new(self.x, self.y, self.width, self.height)
    }

    /// Right edge, saturating at the integer limits.
    pub fn right(self) -> i32 {
        self.x
            .saturating_add(self.width.min(i32::MAX as u32) as i32)
    }

    /// Bottom edge, saturating at the integer limits.
    pub fn bottom(self) -> i32 {
        self.y
            .saturating_add(self.height.min(i32::MAX as u32) as i32)
    }
}

/// The observed state of a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WindowState {
    /// Ordinary visible window.
    Normal,
    /// Minimized/iconified/hidden.
    Minimized,
    /// Maximized/zoomed.
    Maximized,
    /// Covering its display.
    Fullscreen,
}

impl WindowState {
    /// Stable lower-case label for UI and logs.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Minimized => "minimized",
            Self::Maximized => "maximized",
            Self::Fullscreen => "fullscreen",
        }
    }
}

impl fmt::Display for WindowState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// A bounded snapshot of one top-level window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowInfo {
    /// Opaque window identity. Never zero; valid only for the current snapshot
    /// or until the native window is destroyed.
    pub id: u64,
    /// Bounded, sanitized window title.
    pub title: String,
    /// Bounded, sanitized application label (executable stem, bundle name or
    /// WM_CLASS class).
    pub app: String,
    /// Owning process id, or zero if the backend does not expose one.
    pub pid: u32,
    /// Outer window rectangle; empty if the backend does not expose geometry.
    pub bounds: WindowBounds,
    /// Whether this window is focused/active at snapshot time.
    pub focused: bool,
    /// Deterministic display index, when the platform exposes one.
    pub display: Option<u32>,
    /// Observed state.
    pub state: WindowState,
}

impl WindowInfo {
    /// Builds a snapshot, truncating and sanitizing free-form labels.
    #[allow(clippy::too_many_arguments)] // The snapshot mirrors the public fields exactly.
    pub fn new(
        id: u64,
        title: impl Into<String>,
        app: impl Into<String>,
        pid: u32,
        bounds: WindowBounds,
        focused: bool,
        display: Option<u32>,
        state: WindowState,
    ) -> Self {
        Self {
            id,
            title: sanitize_text(&title.into(), MAX_WINDOW_TITLE_CHARS),
            app: sanitize_text(&app.into(), MAX_WINDOW_APP_CHARS),
            pid,
            bounds,
            focused,
            display,
            state,
        }
    }
}

/// A window request. Labels are stable for CLI/UI parsing and logs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WindowAction {
    /// Bring the window to the foreground.
    Focus,
    /// Minimize/iconify the window.
    Minimize,
    /// Maximize/zoom the window.
    Maximize,
    /// Restore a minimized or maximized window.
    Restore,
    /// Center the window on its current work area.
    Center,
    /// Snap to the left half of the work area.
    LeftHalf,
    /// Snap to the right half of the work area.
    RightHalf,
    /// Snap to the top half of the work area.
    TopHalf,
    /// Snap to the bottom half of the work area.
    BottomHalf,
    /// Move to the next display in deterministic left-to-right order.
    NextDisplay,
    /// Move to the previous display in deterministic left-to-right order.
    PreviousDisplay,
}

impl WindowAction {
    /// Every action, in stable display order.
    pub const ALL: &'static [WindowAction] = &[
        Self::Focus,
        Self::Center,
        Self::LeftHalf,
        Self::RightHalf,
        Self::TopHalf,
        Self::BottomHalf,
        Self::NextDisplay,
        Self::PreviousDisplay,
        Self::Minimize,
        Self::Maximize,
        Self::Restore,
    ];

    /// Stable, lower-case label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Focus => "focus",
            Self::Minimize => "minimize",
            Self::Maximize => "maximize",
            Self::Restore => "restore",
            Self::Center => "center",
            Self::LeftHalf => "left-half",
            Self::RightHalf => "right-half",
            Self::TopHalf => "top-half",
            Self::BottomHalf => "bottom-half",
            Self::NextDisplay => "next-display",
            Self::PreviousDisplay => "previous-display",
        }
    }

    /// Parses a stable label or a common alias.
    ///
    /// Parsing is case-insensitive, ignores surrounding whitespace and accepts
    /// `_` in place of `-`. Unknown input returns `None`.
    pub fn parse(value: &str) -> Option<Self> {
        let normalized = value.trim().to_ascii_lowercase().replace('_', "-");
        match normalized.as_str() {
            "focus" | "activate" | "switch" => Some(Self::Focus),
            "minimize" | "minimise" | "iconify" => Some(Self::Minimize),
            "maximize" | "maximise" | "zoom" => Some(Self::Maximize),
            "restore" | "unmaximize" => Some(Self::Restore),
            "center" | "centre" => Some(Self::Center),
            "left-half" | "left" | "snap-left" => Some(Self::LeftHalf),
            "right-half" | "right" | "snap-right" => Some(Self::RightHalf),
            "top-half" | "top" | "snap-top" => Some(Self::TopHalf),
            "bottom-half" | "bottom" | "snap-bottom" => Some(Self::BottomHalf),
            "next-display" | "next-monitor" | "next" => Some(Self::NextDisplay),
            "previous-display" | "prev-display" | "previous-monitor" | "prev-monitor"
            | "previous" | "prev" => Some(Self::PreviousDisplay),
            _ => None,
        }
    }
}

impl fmt::Display for WindowAction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// Error returned by [`WindowAction::from_str`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowActionParseError {
    value: String,
}

impl fmt::Display for WindowActionParseError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "unknown window action: {}", self.value)
    }
}

impl std::error::Error for WindowActionParseError {}

impl FromStr for WindowAction {
    type Err = WindowActionParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value).ok_or_else(|| WindowActionParseError {
            value: sanitize_text(value, 64),
        })
    }
}

/// Capability of one window-management operation.
///
/// Reasons are owned `String`s rather than `&'static str` so a runtime probe
/// (a missing Wayland protocol, an X11 connection error, a missing macOS
/// permission) can report dynamic detail without a fixed catalogue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowCapability {
    /// The operation is implemented for this host.
    Available,
    /// The operation cannot be performed on this host.
    Unsupported {
        /// Display-safe reason.
        reason: String,
    },
    /// The operation is implemented but depends on a permission, a window
    /// manager feature or another condition that may fail per request.
    Degraded {
        /// Display-safe reason.
        reason: String,
    },
    /// The user needs to grant operating-system access.
    PermissionRequired { reason: String },
    /// A compositor protocol or desktop integration is needed.
    IntegrationRequired { reason: String },
    /// The native service cannot currently be reached.
    TemporarilyUnavailable { reason: String },
}

impl WindowCapability {
    /// Returns `true` for [`Self::Available`].
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }

    /// Returns `true` for [`Self::Unsupported`].
    pub fn is_unsupported(&self) -> bool {
        matches!(self, Self::Unsupported { .. })
    }

    /// Returns the stable capability label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Available => "available",
            Self::Unsupported { .. } => "unsupported",
            Self::Degraded { .. } => "degraded",
            Self::PermissionRequired { .. } => "permission-required",
            Self::IntegrationRequired { .. } => "integration-required",
            Self::TemporarilyUnavailable { .. } => "temporarily-unavailable",
        }
    }

    /// Returns the reason when the capability is not plain available.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Available => None,
            Self::Unsupported { reason }
            | Self::Degraded { reason }
            | Self::PermissionRequired { reason }
            | Self::IntegrationRequired { reason }
            | Self::TemporarilyUnavailable { reason } => Some(reason),
        }
    }
}

/// Capabilities for the four window-management operations.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowCapabilities {
    /// Enumerating top-level windows.
    pub enumerate: WindowCapability,
    /// Bringing a window to the foreground.
    pub focus: WindowCapability,
    /// Moving/resizing/snapping a window.
    pub move_resize: WindowCapability,
    /// Reporting display work areas.
    pub displays: WindowCapability,
}

impl WindowCapabilities {
    /// Reports every operation as available.
    pub fn all_available() -> Self {
        Self {
            enumerate: WindowCapability::Available,
            focus: WindowCapability::Available,
            move_resize: WindowCapability::Available,
            displays: WindowCapability::Available,
        }
    }

    /// Reports every operation with the same unsupported reason.
    pub fn unsupported(reason: impl Into<String>) -> Self {
        let reason = reason.into();
        Self {
            enumerate: WindowCapability::Unsupported {
                reason: reason.clone(),
            },
            focus: WindowCapability::Unsupported {
                reason: reason.clone(),
            },
            move_resize: WindowCapability::Unsupported {
                reason: reason.clone(),
            },
            displays: WindowCapability::Unsupported { reason },
        }
    }

    /// Returns `true` when every operation is available.
    pub fn is_fully_available(&self) -> bool {
        self.enumerate.is_available()
            && self.focus.is_available()
            && self.move_resize.is_available()
            && self.displays.is_available()
    }
}

/// The observable result of a window action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowOutcome {
    /// The platform observed the requested state or geometry afterwards.
    Applied,
    /// A request was made but the result was not observed or differs.
    Unverified {
        /// Display-safe explanation.
        reason: String,
    },
    /// The platform cannot perform this action.
    Unsupported {
        /// Display-safe explanation.
        reason: String,
    },
    /// The platform or the user's window manager refused the request.
    Denied {
        /// Display-safe explanation.
        reason: String,
    },
}

impl WindowOutcome {
    /// Stable lower-case label.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Unverified { .. } => "unverified",
            Self::Unsupported { .. } => "unsupported",
            Self::Denied { .. } => "denied",
        }
    }

    /// Returns `true` only for [`Self::Applied`].
    pub fn is_applied(&self) -> bool {
        matches!(self, Self::Applied)
    }

    /// Returns the explanation for a non-applied outcome.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Applied => None,
            Self::Unverified { reason }
            | Self::Unsupported { reason }
            | Self::Denied { reason } => Some(reason),
        }
    }
}

impl fmt::Display for WindowOutcome {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Applied => formatter.write_str("applied"),
            Self::Unverified { reason } => write!(formatter, "unverified: {reason}"),
            Self::Unsupported { reason } => write!(formatter, "unsupported: {reason}"),
            Self::Denied { reason } => write!(formatter, "denied: {reason}"),
        }
    }
}

/// A display-safe error from window enumeration or an action request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WindowError {
    /// The host cannot perform the request.
    Unsupported {
        /// Display-safe reason.
        reason: String,
    },
    /// The platform or the user refused the request.
    Denied {
        /// Display-safe reason, including an actionable fix when known.
        reason: String,
    },
    /// The opaque id no longer identifies a live window.
    NotFound {
        /// The rejected id.
        id: u64,
    },
    /// The request was invalid before any native call.
    Invalid {
        /// Display-safe reason.
        reason: String,
    },
    /// A native query or request failed.
    Platform {
        /// Display-safe reason.
        reason: String,
    },
}

impl WindowError {
    /// Returns a display-safe reason.
    pub fn reason(&self) -> String {
        match self {
            Self::Unsupported { reason }
            | Self::Denied { reason }
            | Self::Invalid { reason }
            | Self::Platform { reason } => reason.clone(),
            Self::NotFound { id } => format!("window {id} is no longer available"),
        }
    }

    /// Returns `true` for [`Self::Unsupported`].
    pub fn is_unsupported(&self) -> bool {
        matches!(self, Self::Unsupported { .. })
    }
}

impl fmt::Display for WindowError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported { reason } => write!(formatter, "unsupported: {reason}"),
            Self::Denied { reason } => write!(formatter, "denied: {reason}"),
            Self::NotFound { id } => write!(formatter, "window {id} is no longer available"),
            Self::Invalid { reason } => write!(formatter, "invalid request: {reason}"),
            Self::Platform { reason } => write!(formatter, "platform error: {reason}"),
        }
    }
}

impl std::error::Error for WindowError {}

/// Reports what this host can attempt for window management.
pub fn window_capabilities() -> WindowCapabilities {
    #[cfg(target_os = "linux")]
    if sway::selected() {
        return sway::capabilities();
    }
    #[cfg(target_os = "linux")]
    if x11_imp::is_wayland() {
        return wayland::capabilities();
    }
    imp::capabilities()
}

/// Lists visible, non-tool, top-level windows.
///
/// The launcher's own windows are omitted. Titles and application labels are
/// bounded and control characters are removed.
pub fn list_windows() -> Result<Vec<WindowInfo>, WindowError> {
    #[cfg(target_os = "linux")]
    if sway::selected() {
        return sway::list();
    }
    #[cfg(target_os = "linux")]
    if x11_imp::is_wayland() {
        return wayland::list();
    }
    imp::list()
}

/// Performs one checked action on an opaque window id.
///
/// Returns [`WindowOutcome::Applied`] only when the platform observed the
/// requested result. A request that cannot be confirmed is
/// [`WindowOutcome::Unverified`]; an id that no longer exists is
/// [`WindowError::NotFound`].
pub fn perform_window_action(id: u64, action: WindowAction) -> Result<WindowOutcome, WindowError> {
    if id == 0 {
        return Err(WindowError::Invalid {
            reason: "window id must not be zero".to_owned(),
        });
    }
    #[cfg(target_os = "linux")]
    if sway::selected() {
        return sway::perform(id, action);
    }
    #[cfg(target_os = "linux")]
    if x11_imp::is_wayland() {
        return wayland::perform(id, action);
    }
    imp::perform(id, action)
}

/// Snaps to the left half of `work`.
pub fn snap_left(work: WorkArea) -> WindowBounds {
    WindowBounds::new(work.x, work.y, (work.width / 2).max(1), work.height)
}

/// Snaps to the right half of `work`.
///
/// The right half takes the remainder so the two halves tile the work area
/// even for odd widths.
pub fn snap_right(work: WorkArea) -> WindowBounds {
    let left_width = work.width / 2;
    WindowBounds::new(
        work.x
            .saturating_add(left_width.min(i32::MAX as u32) as i32),
        work.y,
        work.width.saturating_sub(left_width).max(1),
        work.height,
    )
}

/// Snaps to the top half of `work`.
pub fn snap_top(work: WorkArea) -> WindowBounds {
    WindowBounds::new(work.x, work.y, work.width, (work.height / 2).max(1))
}

/// Snaps to the bottom half of `work`.
pub fn snap_bottom(work: WorkArea) -> WindowBounds {
    let top_height = work.height / 2;
    WindowBounds::new(
        work.x,
        work.y
            .saturating_add(top_height.min(i32::MAX as u32) as i32),
        work.width,
        work.height.saturating_sub(top_height).max(1),
    )
}

/// Centers a `width` by `height` window in `work`.
///
/// The requested size is raised to the minimum snap size when the work area is
/// large enough, and clamped to the work area when it is not.
pub fn snap_center(work: WorkArea, width: u32, height: u32) -> WindowBounds {
    let width = width.max(MIN_WINDOW_WIDTH).min(work.width).max(1);
    let height = height.max(MIN_WINDOW_HEIGHT).min(work.height).max(1);
    let x = work
        .x
        .saturating_add((work.width.saturating_sub(width) / 2).min(i32::MAX as u32) as i32);
    let y = work
        .y
        .saturating_add((work.height.saturating_sub(height) / 2).min(i32::MAX as u32) as i32);
    WindowBounds::new(x, y, width, height)
}

/// Fills the entire work area.
pub fn fill_work(work: WorkArea) -> WindowBounds {
    work.bounds()
}

/// Returns display indices sorted deterministically by `(x, y, width, height)`.
pub fn display_order(areas: &[WorkArea]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..areas.len()).collect();
    order.sort_by_key(|&index| {
        let area = areas[index];
        (area.x, area.y, area.width, area.height, index)
    });
    order
}

/// Returns the next display index, wrapping around.
///
/// When `current` is `None` or not present in `areas`, the first display in
/// deterministic order is returned.
pub fn next_display(areas: &[WorkArea], current: Option<usize>) -> Option<usize> {
    if areas.is_empty() {
        return None;
    }
    let order = display_order(areas);
    match current.and_then(|index| order.iter().position(|&candidate| candidate == index)) {
        Some(position) => Some(order[(position + 1) % order.len()]),
        None => Some(order[0]),
    }
}

/// Returns the previous display index, wrapping around.
///
/// When `current` is `None` or not present in `areas`, the last display in
/// deterministic order is returned.
pub fn previous_display(areas: &[WorkArea], current: Option<usize>) -> Option<usize> {
    if areas.is_empty() {
        return None;
    }
    let order = display_order(areas);
    match current.and_then(|index| order.iter().position(|&candidate| candidate == index)) {
        Some(position) => Some(order[(position + order.len() - 1) % order.len()]),
        None => Some(order[order.len() - 1]),
    }
}

/// Finds the display whose work area overlaps `bounds` the most.
///
/// Ties prefer the lower display index so the result is deterministic.
pub fn display_containing(bounds: WindowBounds, areas: &[WorkArea]) -> Option<usize> {
    areas
        .iter()
        .enumerate()
        .max_by_key(|(index, area)| {
            (
                intersection_area(bounds, area.bounds()),
                std::cmp::Reverse(*index),
            )
        })
        .map(|(index, _)| index)
}

fn intersection_area(a: WindowBounds, b: WindowBounds) -> u64 {
    let left = i64::from(a.x).max(i64::from(b.x));
    let top = i64::from(a.y).max(i64::from(b.y));
    let right = i64::from(a.right()).min(i64::from(b.right()));
    let bottom = i64::from(a.bottom()).min(i64::from(b.bottom()));
    if right <= left || bottom <= top {
        0
    } else {
        ((right - left) as u64).saturating_mul((bottom - top) as u64)
    }
}

/// Removes control characters, collapses whitespace and bounds the length.
pub(crate) fn sanitize_text(value: &str, max_chars: usize) -> String {
    let mut output = String::with_capacity(value.len().min(max_chars * 4));
    for (taken, character) in value.chars().enumerate() {
        if taken >= max_chars {
            break;
        }
        if character.is_control() {
            output.push(' ');
        } else {
            output.push(character);
        }
    }
    output.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Detects a Wayland session from the two documented environment variables.
///
/// `XDG_SESSION_TYPE` is matched case-insensitively with `starts_with`, so
/// values such as `wayland` and `wayland-session` are detected. A non-empty
/// `WAYLAND_DISPLAY` is also sufficient. `DISPLAY` is deliberately ignored:
/// XWayland must not be treated as an X11 session.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn linux_session_is_wayland(
    session: Option<&str>,
    wayland_display: Option<&str>,
) -> bool {
    let session_wayland =
        session.is_some_and(|value| value.trim().to_ascii_lowercase().starts_with("wayland"));
    let display_set = wayland_display.is_some_and(|value| !value.trim().is_empty());
    session_wayland || display_set
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod unsupported_imp {
    use super::{WindowAction, WindowCapabilities, WindowError, WindowInfo, WindowOutcome};

    const REASON: &str = "window management is not implemented on this operating system";

    pub(super) fn capabilities() -> WindowCapabilities {
        WindowCapabilities::unsupported(REASON)
    }

    pub(super) fn list() -> Result<Vec<WindowInfo>, WindowError> {
        Err(WindowError::Unsupported {
            reason: REASON.to_owned(),
        })
    }

    pub(super) fn perform(_id: u64, _action: WindowAction) -> Result<WindowOutcome, WindowError> {
        Ok(WindowOutcome::Unsupported {
            reason: REASON.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_labels_round_trip_and_unknown_values_are_rejected() {
        for action in WindowAction::ALL {
            assert_eq!(WindowAction::parse(action.label()), Some(*action));
            assert_eq!(action.to_string(), action.label());
        }
        assert_eq!(
            WindowAction::parse("  SNAP_LEFT "),
            Some(WindowAction::LeftHalf)
        );
        assert_eq!(
            WindowAction::parse("prev-monitor"),
            Some(WindowAction::PreviousDisplay)
        );
        assert_eq!(WindowAction::parse("explode"), None);
        assert!("explode".parse::<WindowAction>().is_err());
        assert!("focus".parse::<WindowAction>().is_ok());
    }

    #[test]
    fn action_list_is_stable_and_unique() {
        let mut labels: Vec<&str> = WindowAction::ALL.iter().map(|a| a.label()).collect();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), WindowAction::ALL.len());
        assert_eq!(WindowAction::ALL.len(), 11);
    }

    #[test]
    fn snap_halves_tile_even_and_odd_work_areas() {
        let work = WorkArea::new(0, 0, 1921, 1081);
        let left = snap_left(work);
        let right = snap_right(work);
        assert_eq!(left.x, 0);
        assert_eq!(left.width, 960);
        assert_eq!(right.x, 960);
        assert_eq!(right.width, 961);
        assert_eq!(left.width + right.width, work.width);

        let top = snap_top(work);
        let bottom = snap_bottom(work);
        assert_eq!(top.y, 0);
        assert_eq!(top.height, 540);
        assert_eq!(bottom.y, 540);
        assert_eq!(bottom.height, 541);
        assert_eq!(top.height + bottom.height, work.height);
    }

    #[test]
    fn snapping_handles_negative_monitor_origins() {
        let work = WorkArea::new(-1920, -200, 1920, 1080);
        assert_eq!(snap_left(work), WindowBounds::new(-1920, -200, 960, 1080));
        assert_eq!(snap_right(work), WindowBounds::new(-960, -200, 960, 1080));
        assert_eq!(snap_top(work), WindowBounds::new(-1920, -200, 1920, 540));
        assert_eq!(snap_bottom(work), WindowBounds::new(-1920, 340, 1920, 540));
        let centered = snap_center(work, 800, 600);
        assert_eq!(centered, WindowBounds::new(-1360, 40, 800, 600));
    }

    #[test]
    fn snapping_a_tiny_work_area_stays_inside_it() {
        for work in [
            WorkArea::new(0, 0, 1, 1),
            WorkArea::new(-4, -4, 3, 2),
            WorkArea::new(10, 20, 100, 50),
        ] {
            for bounds in [
                snap_left(work),
                snap_right(work),
                snap_top(work),
                snap_bottom(work),
                snap_center(work, 0, 0),
                snap_center(work, u32::MAX, u32::MAX),
            ] {
                assert!(bounds.width >= 1);
                assert!(bounds.height >= 1);
                assert!(bounds.x >= work.x, "{bounds:?} vs {work:?}");
                assert!(bounds.y >= work.y, "{bounds:?} vs {work:?}");
                assert!(bounds.right() <= work.right(), "{bounds:?} vs {work:?}");
                assert!(bounds.bottom() <= work.bottom(), "{bounds:?} vs {work:?}");
            }
        }
    }

    #[test]
    fn center_enforces_the_minimum_size_when_the_work_area_allows_it() {
        let work = WorkArea::new(0, 0, 1920, 1080);
        let tiny = snap_center(work, 10, 10);
        assert_eq!(tiny.width, MIN_WINDOW_WIDTH);
        assert_eq!(tiny.height, MIN_WINDOW_HEIGHT);
        let oversized = snap_center(work, 5000, 5000);
        assert_eq!(oversized.width, work.width);
        assert_eq!(oversized.height, work.height);
    }

    #[test]
    fn display_order_is_left_to_right_and_ignores_input_order() {
        let areas = [
            WorkArea::new(1920, 0, 1920, 1080),
            WorkArea::new(-1920, 0, 1920, 1080),
            WorkArea::new(0, 0, 1920, 1080),
        ];
        assert_eq!(display_order(&areas), vec![1, 2, 0]);
        assert_eq!(next_display(&areas, Some(1)), Some(2));
        assert_eq!(next_display(&areas, Some(2)), Some(0));
        assert_eq!(next_display(&areas, Some(0)), Some(1));
        assert_eq!(next_display(&areas, None), Some(1));
        assert_eq!(previous_display(&areas, Some(1)), Some(0));
        assert_eq!(previous_display(&areas, Some(0)), Some(2));
        assert_eq!(previous_display(&areas, None), Some(0));
        assert_eq!(next_display(&[], None), None);
    }

    #[test]
    fn display_ordering_uses_a_stable_tie_break() {
        let areas = [
            WorkArea::new(0, 0, 1920, 1080),
            WorkArea::new(0, 0, 1920, 1080),
            WorkArea::new(0, -1080, 1920, 1080),
        ];
        assert_eq!(display_order(&areas), vec![2, 0, 1]);
        assert_eq!(
            display_containing(WindowBounds::new(700, 300, 300, 300), &areas),
            Some(0)
        );
        assert_eq!(
            display_containing(WindowBounds::new(0, -900, 100, 100), &areas),
            Some(2)
        );
    }

    #[test]
    fn clamping_keeps_a_window_inside_a_negative_work_area() {
        let work = WorkArea::new(-100, -50, 200, 100);
        assert_eq!(
            WindowBounds::new(-500, 500, 50, 50).clamped_to(work),
            WindowBounds::new(-100, 0, 50, 50)
        );
        assert_eq!(
            WindowBounds::new(0, 0, 500, 500).clamped_to(work),
            WindowBounds::new(-100, -50, 200, 100)
        );
    }

    #[test]
    fn snap_center_preserves_a_reasonable_existing_size() {
        let work = WorkArea::new(0, 0, 1920, 1040);
        let bounds = WindowBounds::new(10, 10, 800, 600);
        assert_eq!(
            bounds.centered_in(work),
            WindowBounds::new(560, 220, 800, 600)
        );
    }

    #[test]
    fn wayland_detection_uses_session_type_and_display_without_x11() {
        assert!(linux_session_is_wayland(Some("wayland"), None));
        assert!(linux_session_is_wayland(Some("Wayland-Session"), None));
        assert!(linux_session_is_wayland(None, Some("wayland-0")));
        assert!(linux_session_is_wayland(Some("x11"), Some("wayland-0")));
        assert!(!linux_session_is_wayland(Some("x11"), None));
        assert!(!linux_session_is_wayland(Some("tty"), None));
        assert!(!linux_session_is_wayland(None, None));
        assert!(!linux_session_is_wayland(None, Some("")));
    }

    #[test]
    fn window_snapshots_bound_and_sanitize_free_form_labels() {
        let info = WindowInfo::new(
            7,
            format!("{}\nsecond\tline", "x".repeat(600)),
            "app\0name",
            12,
            WindowBounds::new(-10, -20, 800, 600),
            true,
            Some(2),
            WindowState::Maximized,
        );
        assert_eq!(info.title.chars().count(), 512);
        assert!(!info.title.contains('\n'));
        assert!(!info.title.contains('\t'));
        assert_eq!(info.app, "app name");
        assert_eq!(info.state.label(), "maximized");
        let debug = format!("{info:?}");
        assert!(debug.starts_with("WindowInfo"));
    }

    #[test]
    fn errors_and_outcomes_are_display_safe() {
        let error = WindowError::NotFound { id: 9 };
        assert!(error.to_string().contains('9'));
        assert!(!error.reason().is_empty());
        assert!(WindowError::Unsupported {
            reason: "nope".to_owned()
        }
        .is_unsupported());

        for outcome in [
            WindowOutcome::Applied,
            WindowOutcome::Unverified {
                reason: "not observed".to_owned(),
            },
            WindowOutcome::Unsupported {
                reason: "no protocol".to_owned(),
            },
            WindowOutcome::Denied {
                reason: "refused".to_owned(),
            },
        ] {
            assert!(!outcome.label().is_empty());
            assert!(!outcome.to_string().is_empty());
        }
        assert!(WindowOutcome::Applied.is_applied());
        assert!(!WindowOutcome::Unverified {
            reason: "x".to_owned()
        }
        .is_applied());
    }

    #[test]
    fn capabilities_distinguish_available_from_unsupported() {
        let all = WindowCapabilities::all_available();
        assert!(all.is_fully_available());
        let unsupported = WindowCapabilities::unsupported("wayland");
        assert!(!unsupported.is_fully_available());
        assert!(unsupported.focus.is_unsupported());
        assert_eq!(unsupported.focus.reason(), Some("wayland"));
        assert_eq!(WindowCapability::Available.label(), "available");
    }

    #[test]
    fn zero_ids_are_rejected_before_platform_dispatch() {
        assert_eq!(
            perform_window_action(0, WindowAction::Focus),
            Err(WindowError::Invalid {
                reason: "window id must not be zero".to_owned()
            })
        );
    }
}
