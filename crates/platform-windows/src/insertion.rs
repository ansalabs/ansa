//! Windows clipboard write and paste-input host.
//!
//! This is the native half of the checked insertion transaction owned by
//! `ansa-clipboard`. It performs only documented Win32 operations:
//!
//! * write bounded Unicode `CF_UNICODETEXT`, retrying a busy clipboard;
//! * report the clipboard sequence and a best-effort owner;
//! * observe the target window, process identity/creation time, integrity
//!   permission, secure desktop, IME state and foreground state;
//! * request foreground focus and verify that Windows actually granted it;
//! * inject `Ctrl+V` only after re-checking the clipboard sequence, target
//!   window and foreground state.
//!
//! ## Honest limits
//!
//! * [`InsertionHost::observe_insertion`] returns
//!   [`InsertionEvidence::Unavailable`]. There is no reviewed destination query
//!   here, so automatic insertion is reported as `Unverified`, never
//!   `Inserted`.
//! * There is an unavoidable gap between the final sequence check and
//!   `SendInput`. A concurrent copy that lands in that gap cannot be detected.
//! * `ImmGetContext`/`ImmGetOpenStatus` are best-effort. A null context (for
//!   example another process's window) is treated as "no composition
//!   observed", not as proof that no IME is active.
//! * The clipboard is written with a null owner window. Ownership is therefore
//!   inferred from the observed sequence number when Windows reports no owner
//!   window.
//! * Input injection can be blocked by UIPI or the foreground lock even after
//!   every check passes. A failed `SendInput` is reported as `Failed` and the
//!   transaction falls back to the copy.
//!
//! ## Manual probe
//!
//! Automated tests never write to the real clipboard. On a disposable test
//! workstation, the following overwrites the clipboard with a fixed
//! non-sensitive string and prints only the sequence/owner:
//!
//! ```text
//! cargo test -p ansa-platform-windows --locked --offline -- --ignored real_clipboard_write_probe
//! ```

use std::ffi::c_void;
use std::mem::size_of;
use std::time::Duration;

use ansa_clipboard::{
    ClipboardContent, ClipboardOwner, FocusOutcome, HostFailure, InsertionEvidence, InsertionHost,
    InsertionTarget, ObservedTarget, PasteAttempt, TargetPermission,
};

use crate::FocusTarget;

/// Maximum UTF-16 units accepted by one clipboard write, including the NUL.
///
/// This covers the clipboard crate's absolute 900 KiB item bound with room for
/// multi-byte UTF-16. Larger values are refused instead of truncated.
pub const MAX_WRITE_TEXT_UNITS: usize = 1024 * 1024;

/// Maximum number of `OpenClipboard` attempts for a write.
pub const MAX_OPEN_ATTEMPTS: u32 = 12;

/// Delay between `OpenClipboard` attempts.
pub const OPEN_RETRY_DELAY_MS: u64 = 10;

const CF_UNICODETEXT: u32 = 13;
const GMEM_MOVEABLE: u32 = 0x0002;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_INTEGRITY_LEVEL: u32 = 25;
const MAX_TOKEN_INFORMATION_BYTES: usize = 1024;
const DESKTOP_READOBJECTS: u32 = 0x0001;
const DESKTOP_SWITCHDESKTOP: u32 = 0x0100;
const UOI_NAME: i32 = 2;
const INPUT_KEYBOARD: u32 = 1;
const KEYEVENTF_KEYUP: u32 = 0x0002;
const VK_CONTROL: u16 = 0x11;
const VK_V: u16 = 0x56;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct FileTime {
    low_date_time: u32,
    high_date_time: u32,
}

impl FileTime {
    fn to_u64(self) -> u64 {
        (u64::from(self.high_date_time) << 32) | u64::from(self.low_date_time)
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct KeyboardInput {
    virtual_key: u16,
    scan_code: u16,
    flags: u32,
    time: u32,
    extra_info: usize,
}

/// Present only so the union has the same size/alignment as Win32 `INPUT`.
#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct MouseInput {
    dx: i32,
    dy: i32,
    mouse_data: u32,
    flags: u32,
    time: u32,
    extra_info: usize,
}

#[repr(C)]
#[derive(Clone, Copy)]
union InputData {
    keyboard: KeyboardInput,
    #[allow(dead_code)]
    mouse: MouseInput,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Input {
    kind: u32,
    data: InputData,
}

#[repr(C)]
struct SidAndAttributes {
    sid: *mut c_void,
    attributes: u32,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn OpenClipboard(owner: *mut c_void) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(format: u32, memory: *mut c_void) -> *mut c_void;
    fn GetClipboardSequenceNumber() -> u32;
    fn GetClipboardOwner() -> *mut c_void;
    fn GetWindowThreadProcessId(window: *mut c_void, process_id: *mut u32) -> u32;
    fn IsWindow(window: *mut c_void) -> i32;
    fn GetForegroundWindow() -> *mut c_void;
    fn SetForegroundWindow(window: *mut c_void) -> i32;
    fn SendInput(count: u32, inputs: *const Input, size: i32) -> u32;
    fn OpenInputDesktop(flags: u32, inherit: i32, access: u32) -> *mut c_void;
    fn CloseDesktop(desktop: *mut c_void) -> i32;
    fn GetUserObjectInformationW(
        object: *mut c_void,
        index: i32,
        information: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcessId() -> u32;
    fn GetCurrentProcess() -> *mut c_void;
    fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> *mut c_void;
    fn CloseHandle(handle: *mut c_void) -> i32;
    fn GetProcessTimes(
        process: *mut c_void,
        creation: *mut FileTime,
        exit: *mut FileTime,
        kernel: *mut FileTime,
        user: *mut FileTime,
    ) -> i32;
    fn GlobalAlloc(flags: u32, bytes: usize) -> *mut c_void;
    fn GlobalLock(memory: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(memory: *mut c_void) -> i32;
    fn GlobalFree(memory: *mut c_void) -> *mut c_void;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> i32;
    fn GetTokenInformation(
        token: *mut c_void,
        class: u32,
        information: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> i32;
    fn GetSidSubAuthorityCount(sid: *mut c_void) -> *mut u8;
    fn GetSidSubAuthority(sid: *mut c_void, index: u32) -> *mut u32;
}

#[link(name = "imm32")]
unsafe extern "system" {
    fn ImmGetContext(window: *mut c_void) -> *mut c_void;
    fn ImmGetOpenStatus(context: *mut c_void) -> i32;
    fn ImmReleaseContext(window: *mut c_void, context: *mut c_void) -> i32;
}

/// Query-only process handle used for identity and integrity checks.
struct ProcessHandle {
    raw: *mut c_void,
}

impl ProcessHandle {
    fn open(process_id: u32) -> Option<Self> {
        // SAFETY: OpenProcess takes plain scalar arguments. Only the access
        // needed for read-only identity and token queries is requested.
        let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id) };
        (!raw.is_null()).then_some(Self { raw })
    }

    fn creation_time(&self) -> Option<u64> {
        let mut creation = FileTime::default();
        let mut exit = FileTime::default();
        let mut kernel = FileTime::default();
        let mut user = FileTime::default();
        // SAFETY: the handle came from OpenProcess and all four out-parameters
        // point to distinct, live FileTime values.
        let queried =
            unsafe { GetProcessTimes(self.raw, &mut creation, &mut exit, &mut kernel, &mut user) }
                != 0;
        queried.then(|| creation.to_u64())
    }

    fn permission(&self) -> TargetPermission {
        // SAFETY: GetCurrentProcess returns a process-wide pseudo-handle that
        // is valid for token queries.
        let Some(own) = process_integrity_level(unsafe { GetCurrentProcess() }) else {
            return TargetPermission::Unknown;
        };
        let Some(target) = process_integrity_level(self.raw) else {
            return TargetPermission::Unknown;
        };
        // UIPI blocks input from a lower-integrity process to a higher-integrity
        // window. Equal or lower targets are eligible.
        if target <= own {
            TargetPermission::Allowed
        } else {
            TargetPermission::Denied
        }
    }
}

impl Drop for ProcessHandle {
    fn drop(&mut self) {
        // SAFETY: this value owns the handle and closes it exactly once.
        unsafe {
            let _ = CloseHandle(self.raw);
        }
    }
}

impl std::fmt::Debug for ProcessHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProcessHandle")
            .field("valid", &(!self.raw.is_null()))
            .finish()
    }
}

/// Windows clipboard/insertion host.
#[derive(Debug)]
pub struct WindowsInsertionHost {
    current_process_id: u32,
    last_write_sequence: Option<u64>,
    clipboard_window: Option<isize>,
}

impl Default for WindowsInsertionHost {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsInsertionHost {
    /// Create a host bound to the current process identity.
    #[must_use]
    pub fn new() -> Self {
        Self {
            // SAFETY: GetCurrentProcessId has no preconditions.
            current_process_id: unsafe { GetCurrentProcessId() },
            last_write_sequence: None,
            clipboard_window: None,
        }
    }

    /// Use a launcher-owned HWND when opening the clipboard for a write.
    #[must_use]
    pub fn with_clipboard_window(mut self, hwnd: isize) -> Self {
        self.clipboard_window = Some(hwnd);
        self
    }
}

/// Return the production Windows insertion host.
#[must_use]
pub fn system_insertion_host() -> Box<dyn InsertionHost> {
    Box::new(WindowsInsertionHost::new())
}

/// Convert a checked foreground capture into the insertion target identity.
///
/// `generation` is the caller's invocation counter. Capture the focus target
/// before showing the launcher, convert it, and pass the result to
/// [`ansa_clipboard::TransactionPaste`]. The process creation time is the same
/// FILETIME value observed by [`crate::capture_foreground_target`].
#[must_use]
pub fn insertion_target_from_focus(target: &FocusTarget, generation: u64) -> InsertionTarget {
    let permission = ProcessHandle::open(target.data.pid)
        .map_or(TargetPermission::Unknown, |process| process.permission());
    InsertionTarget {
        process_id: target.data.pid,
        process_created_at: target.data.creation_time,
        window_handle: target.data.hwnd,
        window_thread_id: target.data.thread_id,
        generation,
        permission,
        foreground: true,
    }
}

struct ClipboardGuard;

impl ClipboardGuard {
    fn open(owner: *mut c_void) -> Result<Self, HostFailure> {
        for attempt in 0..MAX_OPEN_ATTEMPTS {
            // SAFETY: this is a borrowed HWND, or null for the callerless
            // fallback. The system validates the handle.
            if unsafe { OpenClipboard(owner) } != 0 {
                return Ok(Self);
            }
            if attempt + 1 < MAX_OPEN_ATTEMPTS {
                std::thread::sleep(Duration::from_millis(OPEN_RETRY_DELAY_MS));
            }
        }
        Err(HostFailure::ClipboardBusy)
    }
}

impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: this guard exists only after a successful OpenClipboard, and
        // CloseClipboard is called exactly once per successful open.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

impl InsertionHost for WindowsInsertionHost {
    fn write_clipboard(&mut self, content: &ClipboardContent) -> Result<u64, HostFailure> {
        let ClipboardContent::Text(text) = content else {
            // File lists and images are not written by this host. Refuse before
            // touching the shared clipboard.
            return Err(HostFailure::Unsupported);
        };
        let mut units = encode_text(text)?;
        let owner = if let Some(hwnd) = self.clipboard_window {
            let window = window_handle(hwnd);
            let mut process_id = 0;
            // SAFETY: User32 validates the HWND; process_id is a writable local.
            unsafe { GetWindowThreadProcessId(window, &mut process_id) };
            if process_id != self.current_process_id {
                wipe_units(&mut units);
                return Err(HostFailure::ClipboardWrite);
            }
            window
        } else {
            std::ptr::null_mut()
        };
        let guard = match ClipboardGuard::open(owner) {
            Ok(guard) => guard,
            Err(error) => {
                wipe_units(&mut units);
                return Err(error);
            }
        };
        let written = write_units(&units);
        // Read the sequence while the clipboard is still open: no other process
        // can take ownership until CloseClipboard, so this value is ours. Reading
        // after the close could race a concurrent copy and misattribute it.
        let sequence = self.clipboard_sequence();
        drop(guard);
        wipe_units(&mut units);
        written?;
        self.last_write_sequence = Some(sequence);
        Ok(sequence)
    }

    fn clipboard_sequence(&mut self) -> u64 {
        // SAFETY: GetClipboardSequenceNumber takes no arguments and only reads
        // a process-wide counter.
        u64::from(unsafe { GetClipboardSequenceNumber() })
    }

    fn clipboard_owner(&mut self) -> ClipboardOwner {
        // SAFETY: GetClipboardOwner takes no arguments.
        let owner = unsafe { GetClipboardOwner() };
        let owner_process = if owner.is_null() {
            None
        } else {
            let mut process_id = 0u32;
            // SAFETY: `owner` is a window handle returned by the clipboard
            // API; the out-parameter points to a live local.
            unsafe { GetWindowThreadProcessId(owner, &mut process_id) };
            (process_id != 0).then_some(process_id)
        };
        let current = self.clipboard_sequence();
        resolve_owner(
            owner_process,
            self.current_process_id,
            current,
            self.last_write_sequence,
        )
    }

    fn observe_target(&mut self, target: &InsertionTarget) -> Result<ObservedTarget, HostFailure> {
        let window = window_handle(target.window_handle);
        // SAFETY: IsWindow inspects a borrowed handle and accepts a null value.
        if unsafe { IsWindow(window) } == 0 {
            return Ok(ObservedTarget {
                exists: false,
                process_id: target.process_id,
                process_created_at: target.process_created_at,
                window_handle: target.window_handle,
                window_thread_id: target.window_thread_id,
                generation: target.generation,
                permission: TargetPermission::Unknown,
                secure_input: false,
                ime_composing: false,
                foreground: false,
            });
        }
        let mut process_id = 0u32;
        // SAFETY: the window handle is live and the out-parameter points to a
        // live local.
        let thread_id = unsafe { GetWindowThreadProcessId(window, &mut process_id) };
        if process_id == 0 || thread_id == 0 {
            return Err(HostFailure::TargetQuery);
        }
        let process = ProcessHandle::open(process_id).ok_or(HostFailure::TargetQuery)?;
        let created = process.creation_time().ok_or(HostFailure::TargetQuery)?;
        let permission = if process_id == self.current_process_id {
            // The launcher's own window is never a clipboard paste target.
            TargetPermission::Denied
        } else {
            process.permission()
        };
        // SAFETY: GetForegroundWindow has no preconditions.
        let foreground = unsafe { GetForegroundWindow() } == window;
        Ok(ObservedTarget {
            exists: true,
            process_id,
            process_created_at: created,
            window_handle: target.window_handle,
            window_thread_id: thread_id,
            generation: target.generation,
            permission,
            secure_input: secure_input_active(),
            ime_composing: ime_composing(window),
            foreground,
        })
    }

    fn request_focus(&mut self, target: &InsertionTarget) -> FocusOutcome {
        let window = window_handle(target.window_handle);
        // SAFETY: IsWindow inspects a borrowed handle and accepts a null value.
        if unsafe { IsWindow(window) } == 0 {
            return FocusOutcome::Denied;
        }
        // SAFETY: GetForegroundWindow has no preconditions.
        if unsafe { GetForegroundWindow() } == window {
            return FocusOutcome::Granted;
        }
        let mut process_id = 0u32;
        // SAFETY: the window handle is live and the out-parameter points to a
        // live local.
        unsafe { GetWindowThreadProcessId(window, &mut process_id) };
        if process_id == 0 || process_id == self.current_process_id {
            return FocusOutcome::Denied;
        }
        // SAFETY: the handle identifies an existing window. Windows may still
        // refuse foreground activation, which is checked below.
        if unsafe { SetForegroundWindow(window) } == 0 {
            return FocusOutcome::Denied;
        }
        // SAFETY: GetForegroundWindow has no preconditions.
        if unsafe { GetForegroundWindow() } == window {
            FocusOutcome::Granted
        } else {
            FocusOutcome::Denied
        }
    }

    fn send_paste(&mut self, target: &InsertionTarget, expected_sequence: u64) -> PasteAttempt {
        if expected_sequence == 0 {
            return PasteAttempt::Failed;
        }
        let window = window_handle(target.window_handle);
        // SAFETY: IsWindow inspects a borrowed handle and accepts a null value.
        if unsafe { IsWindow(window) } == 0 {
            return PasteAttempt::Failed;
        }
        let mut process_id = 0u32;
        // SAFETY: the window handle is live and the out-parameter points to a
        // live local.
        unsafe { GetWindowThreadProcessId(window, &mut process_id) };
        if process_id == 0 || process_id == self.current_process_id {
            return PasteAttempt::Failed;
        }
        // SAFETY: GetClipboardSequenceNumber takes no arguments.
        if u64::from(unsafe { GetClipboardSequenceNumber() }) != expected_sequence {
            return PasteAttempt::Failed;
        }
        // SAFETY: GetForegroundWindow has no preconditions.
        if unsafe { GetForegroundWindow() } != window {
            return PasteAttempt::Failed;
        }
        if secure_input_active() || ime_composing(window) {
            return PasteAttempt::Failed;
        }

        let inputs = [
            key_input(VK_CONTROL, false),
            key_input(VK_V, false),
            key_input(VK_V, true),
            key_input(VK_CONTROL, true),
        ];
        // SAFETY: the array is a valid, live INPUT buffer whose element size is
        // passed explicitly. SendInput copies the events before returning.
        let sent = unsafe {
            SendInput(
                inputs.len() as u32,
                inputs.as_ptr(),
                size_of::<Input>() as i32,
            )
        };
        if sent == inputs.len() as u32 {
            PasteAttempt::Sent
        } else {
            PasteAttempt::Failed
        }
    }

    fn observe_insertion(
        &mut self,
        _target: &InsertionTarget,
        _expected: &ClipboardContent,
    ) -> InsertionEvidence {
        // No reviewed destination query is implemented here. Never fabricate
        // Confirmed; the transaction reports `Unverified` instead.
        InsertionEvidence::Unavailable
    }
}

fn window_handle(handle: isize) -> *mut c_void {
    handle as *mut c_void
}

fn encode_text(text: &str) -> Result<Vec<u16>, HostFailure> {
    let count = text.encode_utf16().count().saturating_add(1);
    if count > MAX_WRITE_TEXT_UNITS {
        return Err(HostFailure::ClipboardWrite);
    }
    let mut units = Vec::with_capacity(count);
    units.extend(text.encode_utf16());
    units.push(0);
    Ok(units)
}

fn wipe_units(units: &mut [u16]) {
    // SAFETY: `units` is an initialized, exclusively borrowed buffer. Volatile
    // writes prevent the compiler from eliding the overwrite.
    for unit in units {
        unsafe {
            std::ptr::write_volatile(unit, 0);
        }
    }
}

fn write_units(units: &[u16]) -> Result<(), HostFailure> {
    if units.is_empty() {
        return Err(HostFailure::ClipboardWrite);
    }
    let bytes = units
        .len()
        .checked_mul(size_of::<u16>())
        .ok_or(HostFailure::ClipboardWrite)?;
    // SAFETY: the clipboard is open (enforced by ClipboardGuard) and the
    // current task owns it. EmptyClipboard takes no arguments.
    if unsafe { EmptyClipboard() } == 0 {
        return Err(HostFailure::ClipboardWrite);
    }
    // SAFETY: GlobalAlloc takes a documented flag and byte count.
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) };
    if memory.is_null() {
        return Err(HostFailure::ClipboardWrite);
    }
    // SAFETY: `memory` is a movable global block of `bytes` bytes.
    let pointer = unsafe { GlobalLock(memory) };
    if pointer.is_null() {
        // SAFETY: `memory` is owned here and was not handed to the clipboard.
        unsafe {
            let _ = GlobalFree(memory);
        }
        return Err(HostFailure::ClipboardWrite);
    }
    // SAFETY: the lock covers `bytes` bytes, `units` has exactly that byte
    // length, and the ranges do not overlap.
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), pointer.cast::<u16>(), units.len());
    }
    // SAFETY: pairs with the successful GlobalLock. The return value reports
    // the remaining lock count and is intentionally ignored.
    unsafe {
        let _ = GlobalUnlock(memory);
    }
    // SAFETY: the clipboard is open and `memory` is a live global block. On
    // success Windows owns the block; on failure it is still ours.
    let stored = unsafe { SetClipboardData(CF_UNICODETEXT, memory) };
    if stored.is_null() {
        // SAFETY: SetClipboardData failed, so ownership did not transfer.
        unsafe {
            let _ = GlobalFree(memory);
        }
        return Err(HostFailure::ClipboardWrite);
    }
    Ok(())
}

fn key_input(key: u16, key_up: bool) -> Input {
    Input {
        kind: INPUT_KEYBOARD,
        data: InputData {
            keyboard: KeyboardInput {
                virtual_key: key,
                scan_code: 0,
                flags: if key_up { KEYEVENTF_KEYUP } else { 0 },
                time: 0,
                extra_info: 0,
            },
        },
    }
}

/// Pure owner decision shared by the native query and unit tests.
///
/// A non-null owner window with a readable process id is authoritative. When
/// Windows reports no owner window (our `OpenClipboard(NULL)` write path), the
/// clipboard is ours only while the sequence still equals the one observed
/// after our write. A zero/unavailable sequence is never treated as ours.
fn resolve_owner(
    owner_process: Option<u32>,
    current_process: u32,
    current_sequence: u64,
    last_write_sequence: Option<u64>,
) -> ClipboardOwner {
    if let Some(process_id) = owner_process {
        if process_id != 0 {
            return if process_id == current_process {
                ClipboardOwner::Ours
            } else {
                ClipboardOwner::Other
            };
        }
    }
    match last_write_sequence {
        Some(0) | None => ClipboardOwner::Unknown,
        Some(sequence) if sequence == current_sequence => ClipboardOwner::Ours,
        Some(_) => ClipboardOwner::Other,
    }
}

fn process_integrity_level(process: *mut c_void) -> Option<u32> {
    let mut token = std::ptr::null_mut();
    // SAFETY: `process` is a live process handle (or the current-process
    // pseudo-handle) and `token` points to a live local.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let level = token_integrity_level(token);
    // SAFETY: `token` was opened here and is owned by this function.
    unsafe {
        let _ = CloseHandle(token);
    }
    level
}

fn token_integrity_level(token: *mut c_void) -> Option<u32> {
    let mut needed = 0u32;
    // SAFETY: a null buffer with zero length asks only for the required size.
    // GetTokenInformation reports insufficient buffer, which is expected here.
    let _ = unsafe {
        GetTokenInformation(
            token,
            TOKEN_INTEGRITY_LEVEL,
            std::ptr::null_mut(),
            0,
            &mut needed,
        )
    };
    if needed == 0 || needed as usize > MAX_TOKEN_INFORMATION_BYTES {
        return None;
    }
    // A `u64` buffer guarantees pointer alignment for SID_AND_ATTRIBUTES.
    let words = (needed as usize).div_ceil(size_of::<u64>());
    let mut buffer = vec![0u64; words];
    // SAFETY: the buffer is writable for `needed` bytes (the allocation is at
    // least that large) and `needed` points to a live local.
    let queried = unsafe {
        GetTokenInformation(
            token,
            TOKEN_INTEGRITY_LEVEL,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    } != 0;
    if !queried || needed as usize > buffer.len() * size_of::<u64>() {
        return None;
    }
    if (needed as usize) < size_of::<SidAndAttributes>() {
        return None;
    }
    // SAFETY: the buffer is at least `needed` bytes and pointer-aligned; the
    // returned SID pointer refers inside this buffer.
    let label = unsafe { std::ptr::read_unaligned(buffer.as_ptr().cast::<SidAndAttributes>()) };
    if label.sid.is_null() {
        return None;
    }
    // SAFETY: `label.sid` is a valid SID inside the token-information buffer.
    let count_pointer = unsafe { GetSidSubAuthorityCount(label.sid) };
    if count_pointer.is_null() {
        return None;
    }
    // SAFETY: `count_pointer` points to the SID's sub-authority count byte.
    let count = u32::from(unsafe { *count_pointer });
    if count == 0 {
        return None;
    }
    // SAFETY: `label.sid` is live and `count - 1` is inside its sub-authority
    // array.
    let rid_pointer = unsafe { GetSidSubAuthority(label.sid, count - 1) };
    if rid_pointer.is_null() {
        return None;
    }
    // SAFETY: `rid_pointer` points to a DWORD sub-authority value.
    Some(unsafe { *rid_pointer })
}

/// Whether the input desktop is the normal interactive desktop.
///
/// `OpenInputDesktop` fails during a secure desktop transition. A successful
/// open still has to report the default desktop name; any other name (for
/// example `Winlogon`) is treated as a secure-input boundary.
fn secure_input_active() -> bool {
    // SAFETY: the call takes plain flags and returns a borrowed desktop handle
    // or null.
    let desktop = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS | DESKTOP_SWITCHDESKTOP) };
    if desktop.is_null() {
        return true;
    }
    let mut name = [0u16; 64];
    let mut needed = 0u32;
    // SAFETY: `name` is writable for its full length and `needed` points to a
    // live local.
    let queried = unsafe {
        GetUserObjectInformationW(
            desktop,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            (name.len() * size_of::<u16>()) as u32,
            &mut needed,
        )
    } != 0;
    // SAFETY: `desktop` was opened here and is owned by this function.
    unsafe {
        let _ = CloseDesktop(desktop);
    }
    if !queried {
        return true;
    }
    desktop_name_is_default(&name)
}

fn desktop_name_is_default(name: &[u16]) -> bool {
    let end = name
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(name.len());
    String::from_utf16_lossy(&name[..end]).eq_ignore_ascii_case("Default")
}

fn ime_composing(window: *mut c_void) -> bool {
    // SAFETY: ImmGetContext takes a window handle and returns a borrowed input
    // context or null.
    let context = unsafe { ImmGetContext(window) };
    if context.is_null() {
        // A null context means no context could be observed. Treat this as "no
        // composition observed", not as proof that no IME is active.
        return false;
    }
    // SAFETY: `context` is a live input context for `window`.
    let open = unsafe { ImmGetOpenStatus(context) } != 0;
    // SAFETY: `context` came from ImmGetContext for `window` and is released
    // exactly once.
    unsafe {
        let _ = ImmReleaseContext(window, context);
    }
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(window_handle: isize) -> InsertionTarget {
        InsertionTarget {
            process_id: 1,
            process_created_at: 2,
            window_handle,
            window_thread_id: 3,
            generation: 4,
            permission: TargetPermission::Allowed,
            foreground: true,
        }
    }

    #[test]
    fn file_list_write_is_refused_before_touching_the_clipboard() {
        let mut host = WindowsInsertionHost::new();
        let files = ClipboardContent::file_list(vec!["C:\\Users\\person\\notes.txt".to_owned()]);
        assert_eq!(host.write_clipboard(&files), Err(HostFailure::Unsupported));
    }

    #[test]
    fn file_time_conversion_combines_high_and_low_words() {
        let time = FileTime {
            low_date_time: 0x89ab_cdef,
            high_date_time: 0x0123_4567,
        };
        assert_eq!(time.to_u64(), 0x0123_4567_89ab_cdef);
    }

    #[test]
    fn text_bounds_are_finite_and_include_the_terminator() {
        assert_eq!(encode_text("hi").expect("text").len(), 3);
        let oversized = "a".repeat(MAX_WRITE_TEXT_UNITS + 1);
        assert!(matches!(
            encode_text(&oversized),
            Err(HostFailure::ClipboardWrite)
        ));
    }

    #[test]
    fn a_missing_window_is_observed_as_absent_without_pasting() {
        let mut host = WindowsInsertionHost::new();
        let observed = host.observe_target(&target(0)).expect("observation");
        assert!(!observed.exists);
        assert_eq!(observed.generation, 4);
        assert_eq!(host.send_paste(&target(0), 9), PasteAttempt::Failed);
        assert_eq!(host.request_focus(&target(0)), FocusOutcome::Denied);
    }

    #[test]
    fn insertion_evidence_is_never_fabricated() {
        let mut host = WindowsInsertionHost::new();
        assert_eq!(
            host.observe_insertion(&target(1), &ClipboardContent::text("probe")),
            InsertionEvidence::Unavailable
        );
    }

    #[test]
    fn an_invalid_clipboard_window_is_rejected_before_the_write() {
        let mut host = WindowsInsertionHost::new().with_clipboard_window(0);
        assert!(matches!(
            host.write_clipboard(&ClipboardContent::text("Ansa probe")),
            Err(HostFailure::ClipboardWrite)
        ));
        assert_eq!(host.last_write_sequence, None);
    }

    #[test]
    fn owner_resolution_prefers_a_readable_owner_window_and_falls_back_to_the_sequence() {
        assert_eq!(
            resolve_owner(Some(10), 10, 5, Some(5)),
            ClipboardOwner::Ours
        );
        assert_eq!(
            resolve_owner(Some(11), 10, 5, Some(5)),
            ClipboardOwner::Other
        );
        assert_eq!(resolve_owner(None, 10, 5, Some(5)), ClipboardOwner::Ours);
        assert_eq!(resolve_owner(None, 10, 6, Some(5)), ClipboardOwner::Other);
        assert_eq!(resolve_owner(None, 10, 5, Some(0)), ClipboardOwner::Unknown);
        assert_eq!(resolve_owner(None, 10, 5, None), ClipboardOwner::Unknown);
    }

    #[test]
    fn only_the_default_desktop_name_is_treated_as_safe() {
        let mut name = [0u16; 16];
        for (index, unit) in "Default".encode_utf16().enumerate() {
            name[index] = unit;
        }
        assert!(desktop_name_is_default(&name));
        for (index, unit) in "Winlogon".encode_utf16().enumerate() {
            name[index] = unit;
        }
        assert!(!desktop_name_is_default(&name));
        assert!(!desktop_name_is_default(&[0u16; 4]));
    }

    #[test]
    fn input_layout_matches_the_win32_contract() {
        // INPUT is a DWORD tag plus a union whose largest member is MOUSEINPUT.
        let expected = if cfg!(target_pointer_width = "64") {
            40
        } else {
            28
        };
        assert_eq!(size_of::<Input>(), expected);
    }

    #[test]
    #[ignore = "writes the real clipboard; run manually on a test workstation"]
    fn real_clipboard_write_probe() {
        // This replaces the clipboard with a fixed non-sensitive string. Run it
        // only on a disposable test workstation.
        let mut host = WindowsInsertionHost::new();
        let content = ClipboardContent::text("Ansa insertion host probe");
        match host.write_clipboard(&content) {
            Ok(sequence) => println!(
                "wrote clipboard sequence {sequence}; owner {:?}",
                host.clipboard_owner()
            ),
            Err(error) => println!("clipboard write returned: {error:?}"),
        }
    }
}
