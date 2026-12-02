//! Checked Windows clipboard reader and image writer.
//!
//! This module reads only:
//!
//! * the clipboard sequence number (`GetClipboardSequenceNumber`);
//! * `CF_UNICODETEXT`;
//! * `CF_HDROP` through `DragQueryFileW`;
//! * registered `PNG`, `CF_DIBV5` and `CF_DIB` image data;
//! * the producer exclusion markers `CanIncludeInClipboardHistory`,
//!   `CanUploadToCloudClipboard`, `Clipboard Viewer Ignore` and
//!   `ExcludeClipboardContentFromMonitorProcessing`;
//! * the best-effort clipboard owner process. A bounded Snipping Tool overlay
//!   hint covers offers Windows flushes before ownership can be read.
//!
//! Reading never writes or clears the clipboard. `OpenClipboard` is retried a bounded number of
//! times and a scoped guard calls `CloseClipboard` on every path, including
//! errors and panics.
//!
//! ## Bounds
//!
//! Text is limited to [`MAX_TEXT_BYTES`], file lists to [`MAX_FILES`] paths and
//! [`MAX_HDROP_UNITS`] aggregate UTF-16 units, with [`MAX_PATH_UNITS`] per path.
//! If a bound is reached the snapshot is marked `truncated` and the filter
//! rejects it, because a partial secret scan is not acceptable.
//!
//! ## Attribution
//!
//! The owner window's process is a hint, not proof of who copied the content.
//! The adapter reports [`SourceConfidence::Probable`] when it can read the
//! process image stem and never invents a name. When attribution fails the
//! field is `None` and confidence is `Unknown`. Snipping Tool may flush the
//! offer to an ownerless system object; a bounded foreground-overlay hint and
//! payload reconciliation keep that screenshot as one attributed row.
//!
//! ## Marker policy
//!
//! `CanIncludeInClipboardHistory` and `CanUploadToCloudClipboard` accept only
//! the documented DWORD value `1` as permission; `0`, any other value and an
//! unreadable DWORD are treated as an opt-out. `Clipboard Viewer Ignore` and
//! `ExcludeClipboardContentFromMonitorProcessing` are presence markers and
//! exclude the whole capture.
//!
//! ## Manual probe
//!
//! Automated tests never read the real clipboard. For a manual adapter probe,
//! copy content from a password manager that sets
//! `ExcludeClipboardContentFromMonitorProcessing`, then run:
//!
//! ```text
//! cargo test -p ansa-clipboard --offline -- --ignored real_clipboard_read_does_not_modify_it --nocapture
//! ```
//!
//! The test prints the safe `Debug` snapshot, which shows marker booleans
//! without clipboard text. Run it only on a test workstation, never on a
//! desktop whose clipboard contains sensitive content.

#[cfg(any(windows, test))]
use crate::ClipboardError;
#[cfg(windows)]
use crate::ClipboardSnapshot;

/// Maximum UTF-16 text bytes read from one snapshot (512 KiB).
pub const MAX_TEXT_BYTES: usize = 512 * 1024;

/// Maximum number of file paths read from one file list.
pub const MAX_FILES: u32 = 1024;

/// Maximum aggregate UTF-16 units across all paths in one file list (1 MiB).
pub const MAX_HDROP_UNITS: u32 = 512 * 1024;

/// Maximum UTF-16 units read for one file path.
pub const MAX_PATH_UNITS: u32 = 32_768;

/// Maximum number of `OpenClipboard` attempts.
pub const MAX_OPEN_ATTEMPTS: u32 = 12;

/// Delay between `OpenClipboard` attempts.
pub const OPEN_RETRY_DELAY_MS: u64 = 10;

/// Read a clipboard snapshot.
///
/// Callers must still run the snapshot through
/// [`crate::filter::evaluate`] before persisting anything.
#[cfg(windows)]
pub(crate) fn read_clipboard_snapshot(
    policy: Option<&crate::CapturePolicy>,
) -> Result<ClipboardSnapshot, ClipboardError> {
    imp::read(policy)
}

#[cfg(windows)]
pub(crate) fn sequence() -> u64 {
    imp::sequence()
}

/// Restore a history image through Win32 using the launcher's live HWND.
#[cfg(windows)]
pub fn write_clipboard_image(
    owner: std::num::NonZeroIsize,
    bytes: &[u8],
    encoding: crate::ImageEncoding,
) -> Result<(), ClipboardError> {
    imp::write_image(owner.get() as *mut std::ffi::c_void, bytes, encoding)
}

/// Write a history text item with the same history-exclusion marker as images.
#[cfg(windows)]
pub fn write_clipboard_text(
    owner: std::num::NonZeroIsize,
    text: &str,
) -> Result<(), ClipboardError> {
    imp::write_text(owner.get() as *mut std::ffi::c_void, text)
}

/// Publish absolute local paths as a copy selection without opening the files.
#[cfg(windows)]
pub fn write_clipboard_files(
    owner: std::num::NonZeroIsize,
    paths: &[String],
) -> Result<(), ClipboardError> {
    imp::write_files(owner.get() as *mut std::ffi::c_void, paths)
}

/// Resolve an icon source for a process previously observed in this session.
#[cfg(windows)]
pub fn clipboard_source_icon(app: &crate::SourceApp) -> Option<String> {
    imp::source_icon(app)
}

#[cfg(windows)]
const SNIPPING_PACKAGE: &str = "Microsoft.ScreenSketch_8wekyb3d8bbwe";

/// Whether a clipboard source is Windows Snipping Tool or its capture host.
#[cfg(windows)]
pub fn is_snipping_tool_source(app: &crate::SourceApp) -> bool {
    imp::is_snipping_source(app.name())
}

/// The source identity used for a Snipping Tool screenshot.
#[cfg(windows)]
#[must_use]
pub fn snipping_tool_source() -> crate::SourceApp {
    crate::SourceApp::new(SNIPPING_PACKAGE).expect("valid Snipping Tool package family")
}

/// Whether Snipping Tool's capture overlay currently has focus.
///
/// The overlay stays foreground while the user selects a region, so this is a
/// reliable precursor to an ownerless screenshot offer. Windows may flush the
/// clipboard owner immediately, which makes process ownership unavailable by
/// the time the image is captured.
#[cfg(windows)]
#[must_use]
pub fn foreground_is_snipping_tool() -> bool {
    imp::foreground_is_snipping_tool()
}

/// Low-latency clipboard change notifications.
///
/// A 700 ms poll can miss the brief interval in which Windows still reports
/// Snipping Tool as the clipboard owner. Reading on `WM_CLIPBOARDUPDATE`
/// captures that attribution before the offer is flushed to an ownerless
/// system object.
#[cfg(windows)]
pub struct ClipboardWatcher {
    receiver: async_channel::Receiver<()>,
    window: isize,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[cfg(windows)]
static WATCHER_SENDER: std::sync::Mutex<Option<async_channel::Sender<()>>> =
    std::sync::Mutex::new(None);

#[cfg(windows)]
impl ClipboardWatcher {
    /// Start the listener thread. The caller must keep this value alive.
    pub fn start() -> Result<Self, String> {
        let (sender, receiver) = async_channel::bounded(1);
        if let Ok(mut slot) = WATCHER_SENDER.lock() {
            *slot = Some(sender);
        }
        let (ready_sender, ready_receiver) = std::sync::mpsc::sync_channel(1);
        let thread = std::thread::Builder::new()
            .name("ansa-clipboard-watcher".to_owned())
            .spawn(move || match create_watcher_window() {
                Ok(window) => {
                    let _ = ready_sender.send(Ok(window.0 as isize));
                    run_watcher_loop();
                }
                Err(error) => {
                    let _ = ready_sender.send(Err(error));
                }
            })
            .map_err(|error| format!("start clipboard watcher: {error}"))?;
        let window = ready_receiver
            .recv()
            .map_err(|_| "clipboard watcher stopped during startup".to_owned())??;
        Ok(Self {
            receiver,
            window,
            thread: Some(thread),
        })
    }

    /// A coalescing stream of clipboard-change signals.
    #[must_use]
    pub fn receiver(&self) -> async_channel::Receiver<()> {
        self.receiver.clone()
    }
}

#[cfg(windows)]
impl std::fmt::Debug for ClipboardWatcher {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ClipboardWatcher")
            .field("window", &self.window)
            .field("running", &self.thread.is_some())
            .finish()
    }
}

#[cfg(windows)]
impl Drop for ClipboardWatcher {
    fn drop(&mut self) {
        use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
        use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

        // SAFETY: the handle came from CreateWindowExW on the watcher thread.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(self.window as *mut std::ffi::c_void)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            )
        };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        if let Ok(mut slot) = WATCHER_SENDER.lock() {
            *slot = None;
        }
    }
}

#[cfg(windows)]
fn watcher_class_name() -> Vec<u16> {
    "AnsaClipboardWatcherClass\0".encode_utf16().collect()
}

#[cfg(windows)]
fn create_watcher_window() -> Result<windows::Win32::Foundation::HWND, String> {
    use windows::Win32::System::DataExchange::AddClipboardFormatListener;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, HWND_MESSAGE, RegisterClassW, WINDOW_EX_STYLE, WINDOW_STYLE, WNDCLASSW,
    };
    use windows::core::PCWSTR;

    let class_name = watcher_class_name();
    let class = WNDCLASSW {
        lpfnWndProc: Some(watcher_proc),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    // SAFETY: `class` and its class-name buffer outlive the call.
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(format!(
            "RegisterClassW: {}",
            windows::core::Error::from_win32()
        ));
    }
    // SAFETY: the class is registered and the name is NUL-terminated.
    let window = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
    }
    .map_err(|error| format!("CreateWindowExW: {error}"))?;
    if let Err(error) = unsafe { AddClipboardFormatListener(window) } {
        // SAFETY: the window is live and owned by this thread.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(window);
        }
        return Err(format!("AddClipboardFormatListener: {error}"));
    }
    Ok(window)
}

#[cfg(windows)]
fn run_watcher_loop() {
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, MSG, TranslateMessage,
    };

    let mut message = MSG::default();
    loop {
        // SAFETY: the message buffer is valid and this thread owns the window.
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 <= 0 {
            break;
        }
        // SAFETY: `message` was filled by GetMessageW.
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

#[cfg(windows)]
unsafe extern "system" fn watcher_proc(
    window: windows::Win32::Foundation::HWND,
    message: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    use windows::Win32::UI::WindowsAndMessaging::{
        DefWindowProcW, DestroyWindow, PostQuitMessage, WM_CLIPBOARDUPDATE, WM_CLOSE, WM_DESTROY,
    };

    match message {
        WM_CLIPBOARDUPDATE => {
            if let Ok(slot) = WATCHER_SENDER.lock()
                && let Some(sender) = slot.as_ref()
            {
                let _ = sender.try_send(());
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: the message loop owns this window.
            let _ = unsafe { DestroyWindow(window) };
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: ends the message loop for this thread.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: forwards an unhandled message for a live window.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BooleanMarkerDecision {
    /// The marker format is absent.
    Absent,
    /// The marker is present with the documented allowed value (`1`).
    Allowed,
    /// The marker is present with any other value, or its DWORD is unreadable.
    Excluded,
}

/// Interpret a boolean clipboard marker.
///
/// Only the documented DWORD value `1` allows capture. `0`, any nonstandard
/// value and an unreadable DWORD all fail closed, so a malformed producer
/// opt-out is not silently treated as permission.
#[cfg(any(windows, test))]
fn boolean_marker_decision(present: bool, value: Option<u32>) -> BooleanMarkerDecision {
    if !present {
        return BooleanMarkerDecision::Absent;
    }
    if value == Some(1) {
        BooleanMarkerDecision::Allowed
    } else {
        BooleanMarkerDecision::Excluded
    }
}

/// Whether one more path fits in the aggregate file-list memory budget.
#[cfg(any(windows, test))]
fn hdrop_budget_allows(consumed_units: usize, requested_units: u32) -> bool {
    consumed_units.saturating_add(requested_units as usize) <= MAX_HDROP_UNITS as usize
}

#[cfg(any(windows, test))]
fn utf16_to_string(units: &[u16]) -> Result<String, ClipboardError> {
    String::from_utf16(units).map_err(|_| ClipboardError::MalformedPayload {
        reason: "clipboard text was not valid UTF-16",
    })
}

#[cfg(windows)]
mod imp {
    use std::collections::VecDeque;
    use std::ffi::c_void;
    use std::sync::{Mutex, OnceLock};
    use std::time::Duration;

    use super::{
        BooleanMarkerDecision, MAX_FILES, MAX_OPEN_ATTEMPTS, MAX_PATH_UNITS, MAX_TEXT_BYTES,
        OPEN_RETRY_DELAY_MS, boolean_marker_decision, hdrop_budget_allows, utf16_to_string,
    };
    use crate::content::wipe_utf16;
    use crate::error::ClipboardError;
    use crate::filter::{ClipboardSnapshot, ExclusionMarkers, SnapshotContent, marker_rejection};
    use crate::model::{SourceApp, SourceConfidence};
    use crate::{CapturePolicy, ImageEncoding, model::MAX_IMAGE_BYTES};

    const CF_DIB: u32 = 8;
    const CF_UNICODETEXT: u32 = 13;
    const CF_HDROP: u32 = 15;
    const CF_DIBV5: u32 = 17;
    const MAX_TEXT_UNITS: usize = MAX_TEXT_BYTES / 2;
    const GMEM_MOVEABLE: u32 = 0x0002;
    const MONITOR_EXCLUSION: &str = "ExcludeClipboardContentFromMonitorProcessing";
    const MAX_ATTRIBUTION_PATH_UNITS: u32 = 32_768;
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const DRAG_QUERY_FILE_COUNT: u32 = u32::MAX;
    static SOURCE_ICONS: Mutex<VecDeque<(SourceApp, String)>> = Mutex::new(VecDeque::new());
    static SNIPPING_ICON: OnceLock<Option<String>> = OnceLock::new();
    use super::SNIPPING_PACKAGE;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(owner: *mut c_void) -> i32;
        fn CloseClipboard() -> i32;
        fn GetClipboardSequenceNumber() -> u32;
        fn EnumClipboardFormats(format: u32) -> u32;
        fn IsClipboardFormatAvailable(format: u32) -> i32;
        fn RegisterClipboardFormatW(name: *const u16) -> u32;
        fn GetClipboardData(format: u32) -> *mut c_void;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, memory: *mut c_void) -> *mut c_void;
        fn GetClipboardOwner() -> *mut c_void;
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowThreadProcessId(window: *mut c_void, process_id: *mut u32) -> u32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalLock(handle: *mut c_void) -> *mut c_void;
        fn GlobalUnlock(handle: *mut c_void) -> i32;
        fn GlobalSize(handle: *mut c_void) -> usize;
        fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
        fn GlobalFree(handle: *mut c_void) -> *mut c_void;
        fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> *mut c_void;
        fn CloseHandle(handle: *mut c_void) -> i32;
        fn QueryFullProcessImageNameW(
            process: *mut c_void,
            flags: u32,
            name: *mut u16,
            size: *mut u32,
        ) -> i32;
        fn GetLastError() -> u32;
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn DragQueryFileW(hdrop: *mut c_void, file: u32, name: *mut u16, cch: u32) -> u32;
    }

    /// Scoped `CloseClipboard` guard.
    struct ClipboardGuard;

    impl ClipboardGuard {
        fn open(owner: *mut c_void) -> Result<Self, ClipboardError> {
            for attempt in 0..MAX_OPEN_ATTEMPTS {
                // SAFETY: `owner` is null for reads or a window handle for
                // writes. Windows validates the handle.
                if unsafe { OpenClipboard(owner) } != 0 {
                    return Ok(Self);
                }
                if attempt + 1 < MAX_OPEN_ATTEMPTS {
                    std::thread::sleep(Duration::from_millis(OPEN_RETRY_DELAY_MS));
                }
            }
            Err(ClipboardError::ClipboardBusy {
                attempts: MAX_OPEN_ATTEMPTS,
            })
        }
    }

    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            // SAFETY: this guard exists only after a successful OpenClipboard,
            // and CloseClipboard is called exactly once per successful open.
            // The return value is ignored because there is no recovery path at
            // drop time.
            let _ = unsafe { CloseClipboard() };
        }
    }

    pub(super) fn sequence() -> u64 {
        // SAFETY: this reads a system counter and takes no arguments.
        u64::from(unsafe { GetClipboardSequenceNumber() })
    }

    pub(super) fn read(
        policy: Option<&CapturePolicy>,
    ) -> Result<ClipboardSnapshot, ClipboardError> {
        let guard = ClipboardGuard::open(std::ptr::null_mut())?;

        // SAFETY: GetClipboardSequenceNumber takes no arguments and only reads
        // a process-wide counter.
        let sequence = sequence();

        let markers = ExclusionMarkers {
            can_include_in_history: boolean_marker("CanIncludeInClipboardHistory"),
            can_upload_to_cloud: boolean_marker("CanUploadToCloudClipboard"),
            viewer_ignore: marker_is_present("Clipboard Viewer Ignore"),
            exclude_from_monitor_processing: marker_is_present(MONITOR_EXCLUSION),
        };
        if policy.is_some_and(|policy| marker_rejection(&markers, policy).is_some()) {
            let mut snapshot = ClipboardSnapshot::text(sequence, "");
            snapshot.markers = markers;
            return Ok(snapshot);
        }
        let attribution = attribution();
        let mut image_formats = [
            (registered_format("PNG"), ImageEncoding::Png, "image/png"),
            (CF_DIBV5, ImageEncoding::DibV5, "image/bmp"),
            (CF_DIB, ImageEncoding::Dib, "image/bmp"),
        ];
        // Win32 lists a native bitmap format before its synthesized variants.
        // Keep the native bytes rather than converting DIB to DIBV5 (or vice versa).
        if first_bitmap_format() == Some(CF_DIB) {
            image_formats.swap(1, 2);
        }
        let offered_types = image_formats
            .iter()
            .filter(|(format, _, _)| format_available(*format))
            .map(|(_, _, mime)| (*mime).to_owned())
            .collect();
        let (content, mime_type, truncated) = if let Some((paths, truncated)) = read_file_list()? {
            (
                SnapshotContent::FileList(paths),
                Some("application/x-windows-file-list"),
                truncated,
            )
        } else if let Some((image, mime)) =
            image_formats.iter().find_map(|&(format, encoding, mime)| {
                read_image(format, encoding).map(|image| (image, mime))
            })
        {
            (image, Some(mime), false)
        } else if let Some((text, truncated)) = read_text()? {
            (SnapshotContent::Text(text), Some("text/plain"), truncated)
        } else if image_formats
            .iter()
            .any(|(format, _, _)| format_available(*format))
        {
            (
                SnapshotContent::Image {
                    reason: "no supported image representation within the capture limit".to_owned(),
                },
                Some("image/bmp"),
                false,
            )
        } else {
            return Err(ClipboardError::NoSupportedFormat);
        };

        // Close the clipboard before constructing the result so no handle
        // escapes this function.
        drop(guard);

        let mut snapshot = ClipboardSnapshot {
            sequence,
            content,
            markers,
            source: None,
            confidence: SourceConfidence::Unknown,
            mime_type: mime_type.map(str::to_owned),
            offered_types,
            truncated,
        };
        if let Some((source, confidence)) = attribution {
            snapshot = snapshot.with_source(source, confidence);
        }
        Ok(snapshot)
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn registered_format(name: &str) -> u32 {
        let wide = wide(name);
        // SAFETY: the UTF-16 buffer is NUL-terminated and lives for the call.
        unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
    }

    fn marker_is_present(name: &str) -> bool {
        let wide = wide(name);
        // SAFETY: the UTF-16 buffer is NUL-terminated and lives for the call.
        let format = unsafe { RegisterClipboardFormatW(wide.as_ptr()) };
        if format == 0 {
            return false;
        }
        // SAFETY: a registered format id is a plain scalar argument.
        (unsafe { IsClipboardFormatAvailable(format) }) != 0
    }

    fn boolean_marker(name: &str) -> Option<bool> {
        let wide = wide(name);
        // SAFETY: the UTF-16 buffer is NUL-terminated and lives for the call.
        let format = unsafe { RegisterClipboardFormatW(wide.as_ptr()) };
        if format == 0 {
            return None;
        }
        // SAFETY: a registered format id is a plain scalar argument.
        let present = (unsafe { IsClipboardFormatAvailable(format) }) != 0;
        let value = if present { read_dword(format) } else { None };
        match boolean_marker_decision(present, value) {
            BooleanMarkerDecision::Absent => None,
            BooleanMarkerDecision::Allowed => Some(true),
            BooleanMarkerDecision::Excluded => Some(false),
        }
    }

    fn read_dword(format: u32) -> Option<u32> {
        // SAFETY: `format` is a clipboard format id and the clipboard is open.
        // The returned handle is owned by the clipboard and is not freed here.
        let handle = unsafe { GetClipboardData(format) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: the handle is a valid clipboard memory handle.
        let size = unsafe { GlobalSize(handle) };
        if size < 4 {
            return None;
        }
        // SAFETY: GlobalLock returns a readable pointer for a valid movable
        // clipboard handle, or null. The lock is released below.
        let pointer = unsafe { GlobalLock(handle) };
        if pointer.is_null() {
            return None;
        }
        // SAFETY: the pointer is readable for at least `size` bytes and
        // `read_unaligned` makes no alignment assumption.
        let value = unsafe { std::ptr::read_unaligned(pointer.cast::<u32>()) };
        // SAFETY: this pairs with the successful GlobalLock above. The return
        // value is ignored because GlobalUnlock reports zero both when the lock
        // count reaches zero and on failure; the lock was still released.
        let _ = unsafe { GlobalUnlock(handle) };
        Some(value)
    }

    fn read_text() -> Result<Option<(String, bool)>, ClipboardError> {
        // SAFETY: a clipboard format id is a plain scalar argument.
        if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) } == 0 {
            return Ok(None);
        }
        // SAFETY: the clipboard is open and the format is available.
        let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
        if handle.is_null() {
            return Err(native("GetClipboardData(CF_UNICODETEXT)"));
        }
        // SAFETY: the handle is a valid clipboard memory handle.
        let size = unsafe { GlobalSize(handle) };
        // SAFETY: GlobalLock returns a readable pointer, or null.
        let pointer = unsafe { GlobalLock(handle) };
        if pointer.is_null() {
            return Err(native("GlobalLock(text)"));
        }

        let capacity = (size / 2).min(MAX_TEXT_UNITS);
        let mut units = Vec::with_capacity(capacity.min(4096));
        let mut terminated = false;
        for index in 0..capacity {
            // SAFETY: the lock covers `size` bytes and index < size / 2.
            let unit = unsafe { std::ptr::read_unaligned(pointer.cast::<u16>().add(index)) };
            if unit == 0 {
                terminated = true;
                break;
            }
            units.push(unit);
        }
        // SAFETY: paired with the successful GlobalLock above; the return value
        // is ignored for the reason documented in `read_dword`.
        let _ = unsafe { GlobalUnlock(handle) };

        let converted = utf16_to_string(&units);
        wipe_utf16(&mut units);
        let text = converted?;
        Ok(Some((text, !terminated)))
    }

    fn read_file_list() -> Result<Option<(Vec<String>, bool)>, ClipboardError> {
        // SAFETY: a clipboard format id is a plain scalar argument.
        if unsafe { IsClipboardFormatAvailable(CF_HDROP) } == 0 {
            return Ok(None);
        }
        // SAFETY: the clipboard is open and CF_HDROP is available.
        let handle = unsafe { GetClipboardData(CF_HDROP) };
        if handle.is_null() {
            return Err(native("GetClipboardData(CF_HDROP)"));
        }

        // SAFETY: `handle` is an HDROP; the count query uses the documented
        // sentinel index and a null buffer.
        let count =
            unsafe { DragQueryFileW(handle, DRAG_QUERY_FILE_COUNT, std::ptr::null_mut(), 0) };
        if count == 0 {
            return Ok(Some((Vec::new(), false)));
        }
        let take = count.min(MAX_FILES);
        let mut truncated = count > take;
        let mut paths = Vec::with_capacity(take as usize);
        let mut consumed_units = 0usize;

        for index in 0..take {
            // SAFETY: `index` is below the reported count; a null buffer with
            // length 0 asks only for the character count.
            let length = unsafe { DragQueryFileW(handle, index, std::ptr::null_mut(), 0) };
            if length == 0 {
                continue;
            }
            if length > MAX_PATH_UNITS || !hdrop_budget_allows(consumed_units, length) {
                truncated = true;
                if length > MAX_PATH_UNITS {
                    continue;
                }
                break;
            }
            consumed_units = consumed_units.saturating_add(length as usize);
            let mut buffer = vec![0u16; length as usize + 1];
            // SAFETY: the buffer is writable for `length + 1` UTF-16 units and
            // the clipboard is still open.
            let written = unsafe {
                DragQueryFileW(handle, index, buffer.as_mut_ptr(), length.saturating_add(1))
            };
            if written == 0 {
                continue;
            }
            buffer.truncate(written as usize);
            let converted = utf16_to_string(&buffer);
            wipe_utf16(&mut buffer);
            paths.push(converted?);
        }

        Ok(Some((paths, truncated)))
    }

    fn format_available(format: u32) -> bool {
        // SAFETY: clipboard format ids are plain scalar arguments.
        format != 0 && unsafe { IsClipboardFormatAvailable(format) } != 0
    }

    fn first_bitmap_format() -> Option<u32> {
        let mut format = 0;
        loop {
            // SAFETY: the clipboard is open; each call uses the previous ID.
            format = unsafe { EnumClipboardFormats(format) };
            match format {
                0 => return None,
                CF_DIB | CF_DIBV5 => return Some(format),
                _ => {}
            }
        }
    }

    fn read_image(format: u32, encoding: ImageEncoding) -> Option<SnapshotContent> {
        if !format_available(format) {
            return None;
        }
        // SAFETY: the clipboard is open and the format is available.
        let handle = unsafe { GetClipboardData(format) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: the handle is a valid clipboard memory handle.
        let size = unsafe { GlobalSize(handle) };
        if !(1..=MAX_IMAGE_BYTES).contains(&size) {
            return None;
        }
        // SAFETY: GlobalLock returns a readable pointer for `size` bytes, or null.
        let pointer = unsafe { GlobalLock(handle) };
        if pointer.is_null() {
            return None;
        }
        // SAFETY: the lock covers `size` bytes for the duration of this copy.
        let bytes = unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), size) };
        let bytes = if encoding == ImageEncoding::Png {
            bytes
                .get(..png_payload_len(bytes).unwrap_or(0))
                .unwrap_or_default()
        } else {
            bytes
        };
        let image = encoding
            .dimensions(bytes)
            .map(|(width, height)| SnapshotContent::ImageData {
                bytes: bytes.to_vec(),
                encoding,
                width,
                height,
            });
        // SAFETY: paired with the successful GlobalLock above.
        let _ = unsafe { GlobalUnlock(handle) };

        image
    }

    // GlobalSize may include allocator padding. Keep the PNG through IEND.
    pub(super) fn png_payload_len(mut bytes: &[u8]) -> Option<usize> {
        let total = bytes.len();
        bytes = bytes.strip_prefix(b"\x89PNG\r\n\x1a\n")?;
        loop {
            let size = u32::from_be_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
            let kind = bytes.get(4..8)?;
            bytes = bytes.get(size.checked_add(12)?..)?;
            if kind == b"IEND" {
                return (size == 0).then_some(total - bytes.len());
            }
        }
    }

    struct ClipboardMemory(*mut c_void);

    impl ClipboardMemory {
        fn new(bytes: &[u8]) -> Result<Self, ClipboardError> {
            // SAFETY: a movable global block is required by SetClipboardData.
            let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) };
            if memory.is_null() {
                return Err(native("GlobalAlloc"));
            }
            let memory = Self(memory);
            // SAFETY: the block is owned by this guard and holds bytes.len() bytes.
            let pointer = unsafe { GlobalLock(memory.0) };
            if pointer.is_null() {
                return Err(native("GlobalLock"));
            }
            // SAFETY: the fresh block is locked and does not alias `bytes`.
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer.cast::<u8>(), bytes.len());
                GlobalUnlock(memory.0);
            }
            Ok(memory)
        }

        fn publish(mut self, format: u32) -> Result<(), ClipboardError> {
            // SAFETY: the clipboard is open for writing and the block is unlocked.
            if unsafe { SetClipboardData(format, self.0) }.is_null() {
                return Err(native("SetClipboardData"));
            }
            self.0 = std::ptr::null_mut();
            Ok(())
        }
    }

    impl Drop for ClipboardMemory {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Windows did not take ownership of this block.
                unsafe { GlobalFree(self.0) };
            }
        }
    }

    pub(super) fn write_image(
        owner: *mut c_void,
        bytes: &[u8],
        encoding: ImageEncoding,
    ) -> Result<(), ClipboardError> {
        if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
            return Err(ClipboardError::InvalidArgument {
                reason: "clipboard image is empty or exceeds the image limit",
            });
        }
        let format = match encoding {
            ImageEncoding::Png => registered_format("PNG"),
            ImageEncoding::Dib => CF_DIB,
            ImageEncoding::DibV5 => CF_DIBV5,
        };
        let fallback = (encoding == ImageEncoding::Png)
            .then(|| png_as_dib_v5(bytes))
            .flatten()
            .and_then(|mut dib| {
                let memory = ClipboardMemory::new(&dib).ok();
                crate::content::wipe_bytes(&mut dib);
                memory
            });
        write_payload(owner, format, bytes, fallback)
    }

    pub(super) fn write_text(owner: *mut c_void, text: &str) -> Result<(), ClipboardError> {
        let mut bytes: Vec<u8> = text
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let result = write_payload(owner, CF_UNICODETEXT, &bytes, None);
        crate::content::wipe_bytes(&mut bytes);
        result
    }

    pub(super) fn write_files(owner: *mut c_void, paths: &[String]) -> Result<(), ClipboardError> {
        let mut bytes = Vec::new();
        let result = encode_dropfiles(paths, &mut bytes)
            .and_then(|()| write_payload(owner, CF_HDROP, &bytes, None));
        crate::content::wipe_bytes(&mut bytes);
        result
    }

    fn encode_dropfiles(paths: &[String], bytes: &mut Vec<u8>) -> Result<(), ClipboardError> {
        use std::path::{Component, Path, Prefix};

        let invalid = ClipboardError::InvalidArgument {
            reason: "file selection must contain bounded absolute local paths",
        };
        if paths.is_empty() || paths.len() > MAX_FILES as usize {
            return Err(invalid);
        }
        // DROPFILES: pFiles, POINT, fNC, fWide. Windows expects UTF-16LE.
        const HEADER: [u8; 20] = [20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0];
        bytes.extend_from_slice(&HEADER);
        for path in paths {
            let native = Path::new(path);
            let local = matches!(
                native.components().next(),
                Some(Component::Prefix(prefix))
                    if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
            );
            let units = path.encode_utf16().count();
            if !local
                || !native.is_absolute()
                || path.contains('\0')
                || units >= MAX_PATH_UNITS as usize
                || !hdrop_budget_allows((bytes.len() - HEADER.len()) / 2, (units + 2) as u32)
            {
                return Err(invalid);
            }
            bytes.extend(path.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
        }
        bytes.extend_from_slice(&[0, 0]);
        Ok(())
    }

    #[cfg(test)]
    #[test]
    fn native_dropfiles_is_readable_by_the_windows_shell_api() {
        let paths = [
            "C:\\Not required to exist\\folder é".to_owned(),
            format!("\\\\?\\C:\\long\\{}雪.txt", "wide-folder\\".repeat(28)),
        ];
        let mut bytes = Vec::new();
        encode_dropfiles(&paths, &mut bytes).unwrap();
        assert!(bytes.ends_with(&[0, 0, 0, 0]));
        let memory = ClipboardMemory::new(&bytes).unwrap();
        // SAFETY: the memory holds a live DROPFILES block; a null output buffer
        // requests the count, then each path's required buffer length.
        assert_eq!(
            unsafe { DragQueryFileW(memory.0, DRAG_QUERY_FILE_COUNT, std::ptr::null_mut(), 0) },
            2
        );
        for (index, path) in paths.iter().enumerate() {
            // SAFETY: the block is still live and `buffer` has `length + 1`
            // writable UTF-16 code units, including the terminator.
            let length = unsafe { DragQueryFileW(memory.0, index as u32, std::ptr::null_mut(), 0) };
            let mut buffer = vec![0; length as usize + 1];
            let copied =
                unsafe { DragQueryFileW(memory.0, index as u32, buffer.as_mut_ptr(), length + 1) };
            assert_eq!(copied, length);
            assert_eq!(
                String::from_utf16(&buffer[..length as usize]).unwrap(),
                *path
            );
        }
        for invalid in ["relative", "\\\\remote\\share\\file", "C:\\file\0hidden"] {
            let mut bytes = Vec::new();
            assert!(encode_dropfiles(&[invalid.to_owned()], &mut bytes).is_err());
        }
    }

    fn write_payload(
        owner: *mut c_void,
        format: u32,
        bytes: &[u8],
        fallback: Option<ClipboardMemory>,
    ) -> Result<(), ClipboardError> {
        let exclusion_format = registered_format(MONITOR_EXCLUSION);
        if format == 0 || exclusion_format == 0 {
            return Err(native("RegisterClipboardFormatW"));
        }
        let original = ClipboardMemory::new(bytes)?;
        let exclusion = ClipboardMemory::new(&[0; 4])?;
        let copy_effect = if format == CF_HDROP {
            let effect = registered_format("Preferred DropEffect");
            if effect == 0 {
                return Err(native("RegisterClipboardFormatW"));
            }
            Some((effect, ClipboardMemory::new(&1u32.to_le_bytes())?))
        } else {
            None
        };
        let _guard = ClipboardGuard::open(owner)?;
        // SAFETY: the guard holds an open clipboard with a non-null owner.
        if unsafe { EmptyClipboard() } == 0 {
            return Err(native("EmptyClipboard"));
        }
        exclusion.publish(exclusion_format)?;
        if let Some((effect, memory)) = copy_effect {
            memory.publish(effect)?;
        }
        original.publish(format)?;
        if let Some(fallback) = fallback {
            // The original is already available even if the optional
            // representation for bitmap-only consumers fails.
            let _ = fallback.publish(CF_DIBV5);
        }
        Ok(())
    }

    pub(super) fn png_as_dib_v5(bytes: &[u8]) -> Option<Vec<u8>> {
        let image = ImageEncoding::Png.decode(bytes)?.into_rgba8();
        const HEADER_BYTES: usize = 124;
        let size = image.as_raw().len();
        if size > MAX_IMAGE_BYTES - HEADER_BYTES {
            return None;
        }
        let mut dib = Vec::with_capacity(HEADER_BYTES + size);
        dib.resize(HEADER_BYTES, 0);
        dib[0..4].copy_from_slice(&(HEADER_BYTES as u32).to_le_bytes());
        dib[4..8].copy_from_slice(&image.width().to_le_bytes());
        dib[8..12].copy_from_slice(&(-(image.height() as i32)).to_le_bytes()); // top-down
        dib[12..14].copy_from_slice(&1u16.to_le_bytes()); // planes
        dib[14..16].copy_from_slice(&32u16.to_le_bytes()); // bits per pixel
        dib[16..20].copy_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
        dib[20..24].copy_from_slice(&(size as u32).to_le_bytes());
        dib[40..44].copy_from_slice(&0x00ff0000u32.to_le_bytes()); // red
        dib[44..48].copy_from_slice(&0x0000ff00u32.to_le_bytes()); // green
        dib[48..52].copy_from_slice(&0x000000ffu32.to_le_bytes()); // blue
        dib[52..56].copy_from_slice(&0xff000000u32.to_le_bytes()); // alpha
        dib[56..60].copy_from_slice(&0x73524742u32.to_le_bytes()); // LCS_sRGB
        dib[108..112].copy_from_slice(&4u32.to_le_bytes()); // LCS_GM_IMAGES
        let mut rgba = image.into_raw();
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        dib.extend_from_slice(&rgba);
        crate::content::wipe_bytes(&mut rgba);
        Some(dib)
    }

    fn attribution() -> Option<(SourceApp, SourceConfidence)> {
        // SAFETY: GetClipboardOwner takes no arguments.
        let owner = unsafe { GetClipboardOwner() };
        process_source(owner)
    }

    pub(super) fn foreground_is_snipping_tool() -> bool {
        use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

        static LAST_FOREGROUND: AtomicIsize = AtomicIsize::new(0);
        static LAST_WAS_SNIPPING: AtomicBool = AtomicBool::new(false);

        // SAFETY: GetForegroundWindow has no preconditions.
        let foreground = unsafe { GetForegroundWindow() } as isize;
        if foreground == 0 {
            LAST_FOREGROUND.store(0, Ordering::Relaxed);
            LAST_WAS_SNIPPING.store(false, Ordering::Relaxed);
            return false;
        }
        if foreground == LAST_FOREGROUND.load(Ordering::Relaxed) {
            return LAST_WAS_SNIPPING.load(Ordering::Relaxed);
        }
        let is_snipping = process_source(foreground as *mut c_void)
            .is_some_and(|(app, _)| is_snipping_source(app.name()));
        LAST_FOREGROUND.store(foreground, Ordering::Relaxed);
        LAST_WAS_SNIPPING.store(is_snipping, Ordering::Relaxed);
        is_snipping
    }

    fn process_source(window: *mut c_void) -> Option<(SourceApp, SourceConfidence)> {
        if window.is_null() {
            return None;
        }
        let mut process_id = 0u32;
        // SAFETY: `window` is a live handle observed above and the
        // out-parameter points to a live local.
        unsafe { GetWindowThreadProcessId(window, &mut process_id) };
        if process_id == 0 {
            return None;
        }

        // SAFETY: OpenProcess is called with query-only access and a plain pid.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
        if process.is_null() {
            return None;
        }

        let mut buffer = vec![0u16; MAX_ATTRIBUTION_PATH_UNITS as usize];
        let mut size = MAX_ATTRIBUTION_PATH_UNITS;
        // SAFETY: the buffer is writable for `size` UTF-16 units and `size`
        // points to a live local initialized to that capacity.
        let queried =
            unsafe { QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut size) } != 0;
        // SAFETY: the handle came from OpenProcess and is owned here.
        let _ = unsafe { CloseHandle(process) };
        if !queried || size == 0 {
            return None;
        }
        buffer.truncate(size as usize);

        let path = String::from_utf16_lossy(&buffer);
        let app = SourceApp::windows_executable(&path)?;
        if let Ok(mut icons) = SOURCE_ICONS.lock() {
            icons.retain(|(source, _)| !source.same_application(&app));
            if icons.len() == 64 {
                icons.pop_front();
            }
            icons.push_back((app.clone(), path));
        }
        Some((app, SourceConfidence::Probable))
    }

    pub(super) fn source_icon(app: &SourceApp) -> Option<String> {
        let observed = SOURCE_ICONS
            .lock()
            .ok()?
            .iter()
            .find_map(|(source, path)| source.same_application(app).then(|| path.clone()));
        observed.or_else(|| {
            if is_snipping_source(app.name()) {
                SNIPPING_ICON.get_or_init(installed_snipping_icon).clone()
            } else {
                None
            }
        })
    }

    pub(super) fn is_snipping_source(name: &str) -> bool {
        [
            SNIPPING_PACKAGE,
            "SnippingTool",
            "ScreenSketch",
            "ScreenClippingHost",
        ]
        .iter()
        .any(|source| name.eq_ignore_ascii_case(source))
    }

    pub(super) fn installed_snipping_icon() -> Option<String> {
        use windows::Win32::Storage::Packaging::Appx::{
            GetPackagePathByFullName, GetPackagesByPackageFamily,
        };
        use windows::core::{PCWSTR, PWSTR};

        let family = wide(SNIPPING_PACKAGE);
        let mut names = [PWSTR::null(); 16];
        let mut names_buffer = [0u16; 4096];
        let mut count = names.len() as u32;
        let mut length = names_buffer.len() as u32;
        // SAFETY: both arrays are writable to their supplied capacities. The
        // returned names point into names_buffer, which remains in scope.
        let result = unsafe {
            GetPackagesByPackageFamily(
                PCWSTR(family.as_ptr()),
                &mut count,
                Some(names.as_mut_ptr()),
                &mut length,
                Some(PWSTR(names_buffer.as_mut_ptr())),
            )
        };
        if result.0 == 0 {
            for name in names.get(..count as usize)? {
                let mut path = [0u16; 1024];
                let mut length = path.len() as u32;
                // SAFETY: `name` was returned by AppModel and `path` is
                // writable to the supplied length.
                if unsafe {
                    GetPackagePathByFullName(
                        PCWSTR(name.0),
                        &mut length,
                        Some(PWSTR(path.as_mut_ptr())),
                    )
                }
                .0 != 0
                {
                    continue;
                }
                let end = path.iter().position(|unit| *unit == 0)?;
                let root = std::path::PathBuf::from(String::from_utf16_lossy(&path[..end]));
                let executable = root.join("SnippingTool").join("SnippingTool.exe");
                if executable.is_file() {
                    return executable.to_str().map(str::to_owned);
                }
            }
        }
        let executable = std::env::var_os("SystemRoot")
            .map(std::path::PathBuf::from)?
            .join("System32")
            .join("SnippingTool.exe");
        if executable.is_file() {
            executable.to_str().map(str::to_owned)
        } else {
            None
        }
    }

    fn native(operation: &'static str) -> ClipboardError {
        // SAFETY: GetLastError takes no arguments and only reads thread-local
        // state.
        let os_code = unsafe { GetLastError() };
        ClipboardError::Native { operation, os_code }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_decoding_is_strict() {
        assert_eq!(
            utf16_to_string(&[b'h' as u16, b'i' as u16]).expect("valid"),
            "hi"
        );
        assert!(utf16_to_string(&[0xD800]).is_err());
    }

    #[test]
    fn bounds_are_finite_and_consistent() {
        const {
            assert!(MAX_TEXT_BYTES >= 64 * 1024);
            assert!(MAX_FILES >= 1);
            assert!(MAX_PATH_UNITS >= 260);
            assert!(MAX_OPEN_ATTEMPTS >= 1);
            assert!(OPEN_RETRY_DELAY_MS >= 1);
        }
    }

    #[cfg(windows)]
    #[test]
    fn recognises_snipping_tool_and_its_windows_capture_host() {
        for name in [
            "SnippingTool",
            "ScreenSketch",
            "ScreenClippingHost",
            "Microsoft.ScreenSketch_8wekyb3d8bbwe",
        ] {
            assert!(is_snipping_tool_source(
                &crate::SourceApp::new(name).unwrap()
            ));
        }
        assert!(!is_snipping_tool_source(
            &crate::SourceApp::new("Paint").unwrap()
        ));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires Snipping Tool to be installed for the current Windows user"]
    fn resolves_installed_snipping_tool_icon_source() {
        let path = imp::installed_snipping_icon().expect("Snipping Tool executable");
        assert!(std::path::Path::new(&path).is_file());
        assert!(path.ends_with("SnippingTool.exe"));
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "reads the real clipboard; run manually on a test machine"]
    fn real_clipboard_read_does_not_modify_it() {
        // This is intentionally ignored: an automated test must not inspect a
        // developer's clipboard. The adapter only calls OpenClipboard for
        // reading and never EmptyClipboard/SetClipboardData. Run with
        // --ignored on a test workstation; Debug output contains marker
        // booleans and shape metadata, never clipboard text.
        match read_clipboard_snapshot(None) {
            Ok(snapshot) => println!("{snapshot:?}"),
            Err(error) => println!("clipboard read returned: {error}"),
        }
    }

    #[test]
    fn boolean_markers_fail_closed_except_for_the_documented_value() {
        assert_eq!(
            boolean_marker_decision(false, None),
            BooleanMarkerDecision::Absent
        );
        assert_eq!(
            boolean_marker_decision(true, Some(1)),
            BooleanMarkerDecision::Allowed
        );
        assert_eq!(
            boolean_marker_decision(true, Some(0)),
            BooleanMarkerDecision::Excluded
        );
        assert_eq!(
            boolean_marker_decision(true, Some(2)),
            BooleanMarkerDecision::Excluded
        );
        assert_eq!(
            boolean_marker_decision(true, Some(0x30)),
            BooleanMarkerDecision::Excluded
        );
        assert_eq!(
            boolean_marker_decision(true, None),
            BooleanMarkerDecision::Excluded
        );
    }

    #[test]
    fn hdrop_aggregate_budget_is_bounded() {
        assert!(hdrop_budget_allows(0, MAX_HDROP_UNITS));
        assert!(!hdrop_budget_allows(1, MAX_HDROP_UNITS));
        assert!(!hdrop_budget_allows(MAX_HDROP_UNITS as usize, 1));
        assert!(hdrop_budget_allows(100, 200));
    }

    #[cfg(windows)]
    #[test]
    fn dib_is_decodable_without_a_file_header() {
        let width = 2i32;
        let height = 2i32;
        let row_bytes = (width as usize * 24).div_ceil(32) * 4;
        let pixels = row_bytes * height as usize;
        let mut dib = vec![0u8; 40 + pixels];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&width.to_le_bytes());
        dib[8..12].copy_from_slice(&height.to_le_bytes());
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&24u16.to_le_bytes());
        let decoded = crate::ImageEncoding::Dib.decode(&dib).expect("decode DIB");
        assert_eq!((decoded.width(), decoded.height()), (2, 2));
    }

    #[cfg(windows)]
    #[test]
    fn png_copy_keeps_the_original_and_generates_a_full_size_bitmap_fallback() {
        let rgba = image::RgbaImage::from_fn(2, 3, |x, y| {
            image::Rgba([x as u8 * 126, y as u8 * 80, 27, 119])
        });
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(rgba.clone())
            .write_to(&mut png, image::ImageFormat::Png)
            .unwrap();
        let mut padded = png.into_inner();
        let original_len = padded.len();
        padded.extend_from_slice(&[0; 8]);
        assert_eq!(imp::png_payload_len(&padded), Some(original_len));

        let bitmap = imp::png_as_dib_v5(&padded[..original_len]).expect("bitmap fallback");
        let decoded = crate::ImageEncoding::DibV5.decode(&bitmap).unwrap();
        assert_eq!(decoded.into_rgba8(), rgba);
    }
}

#[cfg(all(windows, test))]
mod clipboard_probe {
    #[test]
    #[ignore = "diagnostic: reads the current clipboard snapshot"]
    fn print_clipboard_snapshot() {
        match super::read_clipboard_snapshot(None) {
            Ok(snapshot) => println!("{snapshot:?}"),
            Err(error) => println!("error: {error}"),
        }
    }

    #[test]
    #[ignore = "diagnostic: requires an interactive Windows session"]
    fn clipboard_watcher_delivers_an_update() {
        let watcher = super::ClipboardWatcher::start().expect("watcher start");
        let receiver = watcher.receiver();
        super::imp::write_text(std::ptr::null_mut(), "watcher probe").expect("write");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            if receiver.try_recv().is_ok() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        panic!("no clipboard update delivered");
    }
}
