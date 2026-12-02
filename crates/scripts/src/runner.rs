//! Supervised local process execution with bounded, line-oriented events.
//!
//! # Process model
//!
//! [`ScriptRunner::start`] spawns the program directly with its argument vector
//! (`std::process::Command`; no `cmd.exe` or `sh -c` wrapper). Standard input is
//! `NUL`, while stdout and stderr are piped into bounded reader threads.
//!
//! The environment is cleared and rebuilt from an explicit allowlist plus the
//! script's own overrides. On Windows the allowlist is `PATH`, `PATHEXT`,
//! `SystemRoot`, `SystemDrive`, `WINDIR`, `TEMP`, `TMP`, `USERPROFILE`,
//! `HOMEDRIVE`, `HOMEPATH`, `APPDATA`, `LOCALAPPDATA`, `PROGRAMDATA`,
//! `PROGRAMFILES`, `PROGRAMFILES(X86)`, `PUBLIC`, `COMSPEC`,
//! `NUMBER_OF_PROCESSORS` and `PROCESSOR_ARCHITECTURE`. On Unix it is `PATH`,
//! `HOME`, `USER`, `LOGNAME`, `SHELL`, `LANG`, `LC_ALL`, `LC_CTYPE`, `TERM` and
//! `TMPDIR`. Script overrides are applied last, so a script may replace any
//! allowlisted value.
//!
//! # Bounded delivery
//!
//! Each run has a bounded channel of [`DEFAULT_EVENT_CAPACITY`] events. Reader
//! threads use non-blocking sends; when the queue is full the line is dropped
//! and counted. [`ScriptRunner::try_recv`] reports observed drops as
//! [`ScriptEvent::Truncated`] once the queue drains, so memory never grows with
//! a slow consumer. Lines longer than [`MAX_LINE_BYTES`] are truncated to that
//! bound and counted in the same way. Terminal `Exited`/`Killed` events are
//! never silently dropped: when the queue is full they are parked in the run
//! control block and returned after the queued output drains.
//!
//! # Cancellation
//!
//! Windows assigns the direct child to a Job Object immediately after spawn.
//! There is a small race: a grandchild created between `CreateProcess` and
//! `AssignProcessToJobObject` is not covered by the job. Cancellation calls
//! `TerminateJobObject` and falls back to `taskkill /PID <pid> /T /F` (then to
//! direct child termination) if the job path is unavailable or fails. Unix
//! starts the child in its own process group. Cancellation sends SIGTERM and
//! escalates after a bounded grace period while retaining the child identity.
//!
//! Cancellation is best-effort. Processes that deliberately break away from the
//! job or session (detached daemons) can survive; this is reported honestly by
//! [`CancelReport`] / [`KillPath`] and documented as a trust-boundary limit.
//!
//! A normal direct-child exit releases the runner's containment handle without
//! killing remaining descendants. A script that intentionally launches a
//! background process may therefore leave it running after the run is reported
//! `Exited`; only explicit cancellation (or dropping the runner) terminates the
//! captured tree.

use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, Read};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::error::ScriptError;
use crate::model::Script;
use platform::{PlatformTree, terminate_tree};

/// Default maximum concurrent runs per runner.
pub const DEFAULT_MAX_CONCURRENT_RUNS: usize = 8;
/// Hard maximum concurrent runs per runner.
pub const MAX_CONCURRENT_RUNS_LIMIT: usize = 64;
/// Default per-run event queue capacity.
pub const DEFAULT_EVENT_CAPACITY: usize = 256;
/// Hard per-run event queue capacity.
pub const MAX_EVENT_CAPACITY: usize = 4096;
/// Maximum bytes retained for one stdout/stderr line.
pub const MAX_LINE_BYTES: usize = 8 * 1024;

const READER_BUFFER_BYTES: usize = 16 * 1024;
const PROCESS_POLL_INTERVAL: Duration = Duration::from_millis(10);
const READER_JOIN_TIMEOUT: Duration = Duration::from_secs(2);
const RUN_RETIRE_GRACE: Duration = Duration::from_secs(2);
const CANCEL_WAIT_TIMEOUT: Duration = Duration::from_secs(5);
const CANCEL_FALLBACK_WAIT: Duration = Duration::from_secs(1);

/// Identifies one supervised run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RunId(u64);

impl RunId {
    /// Raw numeric identity, useful for UI state.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl From<u64> for RunId {
    fn from(value: u64) -> Self {
        Self(value)
    }
}

impl std::fmt::Display for RunId {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

impl From<RunId> for u64 {
    fn from(value: RunId) -> Self {
        value.0
    }
}

/// One streamed event from a supervised run.
#[derive(Clone, PartialEq, Eq)]
pub enum ScriptEvent {
    /// The process started successfully.
    Started,
    /// One line from stdout (a trailing newline and `\r` are removed).
    Stdout(String),
    /// One line from stderr (a trailing newline and `\r` are removed).
    Stderr(String),
    /// The direct child exited normally and the aggregate stream is complete.
    Exited {
        /// Exit code, when the platform exposes one.
        code: Option<i32>,
    },
    /// The run was cancelled and the process tree was terminated.
    Killed,
    /// A non-fatal runner error, for example a failed pipe read.
    Error(String),
    /// One or more output lines were dropped or truncated.
    ///
    /// Emitted after currently queued events drain. `dropped` is cumulative for
    /// that report; a later report counts only newer losses.
    Truncated {
        /// Number of lines dropped or truncated in this report.
        dropped: u64,
    },
}

impl std::fmt::Debug for ScriptEvent {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Started => formatter.write_str("Started"),
            Self::Stdout(text) => write!(formatter, "Stdout(<{} bytes>)", text.len()),
            Self::Stderr(text) => write!(formatter, "Stderr(<{} bytes>)", text.len()),
            Self::Exited { code } => write!(formatter, "Exited {{ code: {code:?} }}"),
            Self::Killed => formatter.write_str("Killed"),
            Self::Error(reason) => write!(formatter, "Error({reason:?})"),
            Self::Truncated { dropped } => {
                write!(formatter, "Truncated {{ dropped: {dropped} }}")
            }
        }
    }
}

impl ScriptEvent {
    /// Whether this event ends the observable run stream.
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Exited { .. } | Self::Killed)
    }
}

/// Which native mechanism actually terminated the process tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KillPath {
    /// Windows Job Object (`TerminateJobObject`).
    WindowsJobObject,
    /// `taskkill /PID <pid> /T /F` fallback.
    WindowsTaskkillFallback,
    /// Direct `TerminateProcess` fallback (direct child only).
    WindowsDirectChild,
    /// Unix process-group SIGTERM followed by a bounded SIGKILL escalation.
    UnixProcessGroup,
    /// The direct child was already reaped; no numeric Unix PID was signaled.
    AlreadyExited,
    /// Direct child kill only (last resort / unsupported platform).
    DirectChild,
}

impl KillPath {
    /// Stable, display-safe label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::WindowsJobObject => "Windows job object",
            Self::WindowsTaskkillFallback => "taskkill /T fallback",
            Self::WindowsDirectChild => "direct child fallback",
            Self::UnixProcessGroup => "Unix process group",
            Self::AlreadyExited => "already exited",
            Self::DirectChild => "direct child",
        }
    }
}

/// What cancellation actually did and observed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelReport {
    /// The cancelled run.
    pub run: RunId,
    /// Mechanism used to terminate the tree.
    pub kill_path: KillPath,
    /// Whether the direct child was observed to exit.
    pub direct_child_exited: bool,
}

/// Supervises local script processes and exposes bounded events.
#[derive(Debug)]
pub struct ScriptRunner {
    next_run: u64,
    max_concurrent: usize,
    event_capacity: usize,
    runs: BTreeMap<RunId, ActiveRun>,
    cursor: usize,
    last_cancel: Option<CancelReport>,
}

impl Default for ScriptRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl ScriptRunner {
    /// Creates a runner with the default concurrency and queue bounds.
    #[must_use]
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_MAX_CONCURRENT_RUNS, DEFAULT_EVENT_CAPACITY)
    }

    /// Creates a runner with explicit, clamped bounds.
    #[must_use]
    pub fn with_limits(max_concurrent: usize, event_capacity: usize) -> Self {
        Self {
            next_run: 1,
            max_concurrent: max_concurrent.clamp(1, MAX_CONCURRENT_RUNS_LIMIT),
            event_capacity: event_capacity.clamp(1, MAX_EVENT_CAPACITY),
            runs: BTreeMap::new(),
            cursor: 0,
            last_cancel: None,
        }
    }

    /// Configured maximum concurrent runs.
    #[must_use]
    pub fn max_concurrent(&self) -> usize {
        self.max_concurrent
    }

    /// Configured per-run event queue capacity.
    #[must_use]
    pub fn event_capacity(&self) -> usize {
        self.event_capacity
    }

    /// Number of runs that have not reported a terminal event yet.
    #[must_use]
    pub fn active_runs(&self) -> usize {
        self.runs
            .values()
            .filter(|run| !run.control.finished.load(Ordering::Acquire))
            .count()
    }

    /// Starts a script, returning its run identity.
    ///
    /// The script is validated again here, so a draft that bypassed the library
    /// cannot execute an unbounded or empty program. A finished run keeps its
    /// bounded event buffer until [`Self::try_recv`] drains it, so the
    /// concurrency limit also bounds retained per-run memory.
    pub fn start(&mut self, script: &Script) -> Result<RunId, ScriptError> {
        script.validate()?;
        if self.runs.len() >= self.max_concurrent {
            return Err(ScriptError::RunnerCapacity {
                limit: self.max_concurrent,
            });
        }

        let tree = PlatformTree::new();
        let mut command = build_command(script);
        let mut child = command.spawn().map_err(|error| ScriptError::SpawnFailed {
            program: script.program.clone(),
            message: error.to_string(),
        })?;
        let pid = child.id();

        let control = Arc::new(RunControl::new(tree));
        control.pid.store(pid, Ordering::Release);
        control.assign_tree(&child);

        let stdout = child.stdout.take().ok_or(ScriptError::Internal {
            reason: "piped stdout was not available",
        })?;
        let stderr = child.stderr.take().ok_or(ScriptError::Internal {
            reason: "piped stderr was not available",
        })?;

        let (sender, receiver) = sync_channel(self.event_capacity);
        let producers = Arc::new(AtomicUsize::new(3));
        let producers_done = Arc::new(AtomicBool::new(false));
        let event_sender = EventSender {
            sender,
            control: Arc::clone(&control),
        };
        event_sender.send(ScriptEvent::Started);

        let stdout_handle = spawn_reader(
            stdout,
            false,
            event_sender.clone(),
            Arc::clone(&control),
            ProducerGuard::new(Arc::clone(&producers), Arc::clone(&producers_done)),
        );
        let stderr_handle = spawn_reader(
            stderr,
            true,
            event_sender.clone(),
            Arc::clone(&control),
            ProducerGuard::new(Arc::clone(&producers), Arc::clone(&producers_done)),
        );
        let waiter = spawn_waiter(
            child,
            event_sender,
            Arc::clone(&control),
            ProducerGuard::new(producers, producers_done),
            stdout_handle,
            stderr_handle,
        );

        let run = RunId(self.next_run);
        self.next_run = self.next_run.saturating_add(1);
        self.runs.insert(
            run,
            ActiveRun {
                receiver,
                control,
                waiter: Some(waiter),
            },
        );
        Ok(run)
    }

    /// Returns the next queued event from any active run, if one is ready.
    ///
    /// Runs are polled round-robin so one chatty script cannot starve another.
    /// A run is retired once its terminal event has been delivered and its
    /// event stream is drained.
    pub fn try_recv(&mut self) -> Option<ScriptEvent> {
        let ids: Vec<RunId> = self.runs.keys().copied().collect();
        if ids.is_empty() {
            return None;
        }
        let len = ids.len();
        let start = self.cursor % len;
        let mut empty = Vec::new();
        let mut disconnected = Vec::new();
        let mut event = None;
        let mut next_cursor = self.cursor;

        for offset in 0..len {
            let index = (start + offset) % len;
            let id = ids[index];
            let Some(run) = self.runs.get_mut(&id) else {
                continue;
            };
            match run.receiver.try_recv() {
                Ok(value) => {
                    next_cursor = (index + 1) % len;
                    event = Some(value);
                    break;
                }
                Err(error) => {
                    if let Some(terminal) = run.control.take_terminal() {
                        next_cursor = (index + 1) % len;
                        event = Some(terminal);
                        break;
                    }
                    let dropped = run.control.take_dropped();
                    if dropped > 0 {
                        next_cursor = (index + 1) % len;
                        event = Some(ScriptEvent::Truncated { dropped });
                        break;
                    }
                    match error {
                        TryRecvError::Empty => empty.push(id),
                        TryRecvError::Disconnected => disconnected.push(id),
                    }
                }
            }
        }

        self.cursor = next_cursor;
        self.prune_finished(&empty, &disconnected);
        event
    }

    /// Returns the next event for a specific run.
    ///
    /// [`Self::try_recv`] coalesces runs because the frozen `ScriptEvent` shape
    /// carries no run identity. A shell that starts more than one script at a
    /// time should poll each run through this method so output is attributable.
    pub fn try_recv_for(&mut self, run: RunId) -> Option<ScriptEvent> {
        let active = self.runs.get_mut(&run)?;
        if let Some(terminal) = active.control.take_terminal() {
            return Some(terminal);
        }
        match active.receiver.try_recv() {
            Ok(event) => Some(event),
            Err(_) => {
                let dropped = active.control.take_dropped();
                (dropped > 0).then_some(ScriptEvent::Truncated { dropped })
            }
        }
    }

    /// Whether a run exists and has not reported a terminal event.
    #[must_use]
    pub fn running(&self, run: RunId) -> bool {
        self.runs
            .get(&run)
            .is_some_and(|active| !active.control.finished.load(Ordering::Acquire))
    }

    /// The direct child process id for a known run.
    #[must_use]
    pub fn pid(&self, run: RunId) -> Option<u32> {
        self.runs
            .get(&run)
            .map(|active| active.control.pid.load(Ordering::Acquire))
            .filter(|pid| *pid != 0)
    }

    /// Cancels a running script and waits (bounded) for its direct child to
    /// exit. Returns `Ok(false)` when the run is unknown or already finished.
    ///
    /// The `Killed` event remains queued for [`Self::try_recv`].
    pub fn cancel(&mut self, run: RunId) -> Result<bool, ScriptError> {
        Ok(self.cancel_with_report(run)?.is_some())
    }

    /// Cancels a run and returns which mechanism ran and what it observed.
    pub fn cancel_with_report(&mut self, run: RunId) -> Result<Option<CancelReport>, ScriptError> {
        let Some(active) = self.runs.get(&run) else {
            return Ok(None);
        };
        if active.control.finished.load(Ordering::Acquire) {
            return Ok(None);
        }

        let control = Arc::clone(&active.control);
        #[cfg(not(unix))]
        control.cancel_requested.store(true, Ordering::Release);
        let mut kill_path = control.terminate_tree();

        if !wait_for_finished(&control, CANCEL_WAIT_TIMEOUT) {
            let retry = control.terminate_tree();
            if retry != KillPath::AlreadyExited {
                kill_path = retry;
            }
            let _ = wait_for_finished(&control, CANCEL_FALLBACK_WAIT);
        }
        if !control.finished.load(Ordering::Acquire) {
            return Err(ScriptError::CancelTimeout { run: run.get() });
        }

        let direct_child_exited = control
            .exit_status
            .lock()
            .map(|status| status.is_some())
            .unwrap_or(false);
        if let Some(active) = self.runs.get_mut(&run)
            && let Some(waiter) = active.waiter.take()
        {
            let _ = waiter.join();
        }

        let report = CancelReport {
            run,
            kill_path,
            direct_child_exited,
        };
        self.last_cancel = Some(report.clone());
        Ok(Some(report))
    }

    /// The most recent cancellation report, for diagnostics display.
    #[must_use]
    pub fn last_cancel(&self) -> Option<&CancelReport> {
        self.last_cancel.as_ref()
    }

    fn prune_finished(&mut self, empty: &[RunId], disconnected: &[RunId]) {
        let now = Instant::now();
        let removable: Vec<RunId> = self
            .runs
            .iter()
            .filter_map(|(id, active)| {
                if !active.control.finished.load(Ordering::Acquire) {
                    return None;
                }
                let drained_signal = disconnected.contains(id)
                    || (empty.contains(id)
                        && (active.control.producers_done.load(Ordering::Acquire)
                            || active
                                .control
                                .finished_at
                                .lock()
                                .ok()
                                .and_then(|at| *at)
                                .is_some_and(|at| now.duration_since(at) >= RUN_RETIRE_GRACE)));
                drained_signal.then_some(*id)
            })
            .collect();
        for id in removable {
            if let Some(mut active) = self.runs.remove(&id)
                && let Some(waiter) = active.waiter.take()
            {
                let _ = waiter.join();
            }
        }
    }
}

impl Drop for ScriptRunner {
    fn drop(&mut self) {
        let runs: Vec<RunId> = self.runs.keys().copied().collect();
        for run in runs {
            let _ = self.cancel(run);
        }
    }
}

#[derive(Debug)]
struct ActiveRun {
    receiver: Receiver<ScriptEvent>,
    control: Arc<RunControl>,
    waiter: Option<JoinHandle<()>>,
}

#[derive(Debug)]
struct RunControl {
    pid: AtomicU32,
    cancel_requested: AtomicBool,
    finished: AtomicBool,
    finished_at: Mutex<Option<Instant>>,
    pending_terminal: Mutex<Option<ScriptEvent>>,
    dropped: AtomicU64,
    exit_status: Mutex<Option<ExitStatus>>,
    tree: Mutex<PlatformTree>,
    producers_done: AtomicBool,
    reader_detached: AtomicBool,
}

impl RunControl {
    fn new(tree: PlatformTree) -> Self {
        Self {
            pid: AtomicU32::new(0),
            cancel_requested: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            finished_at: Mutex::new(None),
            pending_terminal: Mutex::new(None),
            dropped: AtomicU64::new(0),
            exit_status: Mutex::new(None),
            tree: Mutex::new(tree),
            producers_done: AtomicBool::new(false),
            reader_detached: AtomicBool::new(false),
        }
    }

    fn assign_tree(&self, child: &Child) {
        if let Ok(mut tree) = self.tree.lock() {
            let _ = tree.assign(child);
        }
    }

    #[cfg(not(unix))]
    fn close_tree(&self) {
        if let Ok(mut tree) = self.tree.lock() {
            tree.close();
        }
    }

    fn terminate_tree(&self) -> KillPath {
        terminate_tree(self)
    }

    fn take_dropped(&self) -> u64 {
        self.dropped.swap(0, Ordering::AcqRel)
    }

    fn take_terminal(&self) -> Option<ScriptEvent> {
        self.pending_terminal
            .lock()
            .ok()
            .and_then(|mut terminal| terminal.take())
    }
}

#[derive(Clone)]
struct EventSender {
    sender: SyncSender<ScriptEvent>,
    control: Arc<RunControl>,
}

impl EventSender {
    fn send(&self, event: ScriptEvent) {
        match self.sender.try_send(event) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => {
                self.control.dropped.fetch_add(1, Ordering::AcqRel);
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }

    /// Terminal events are never silently dropped. If the bounded queue is
    /// full they are parked in the control block and returned by `try_recv`
    /// once the queued output drains.
    fn send_terminal(&self, event: ScriptEvent) {
        match self.sender.try_send(event) {
            Ok(()) => {}
            Err(TrySendError::Full(event)) => {
                if let Ok(mut slot) = self.control.pending_terminal.lock() {
                    *slot = Some(event);
                }
            }
            Err(TrySendError::Disconnected(_)) => {}
        }
    }
}

struct ProducerGuard {
    remaining: Arc<AtomicUsize>,
    done: Arc<AtomicBool>,
}

impl ProducerGuard {
    fn new(remaining: Arc<AtomicUsize>, done: Arc<AtomicBool>) -> Self {
        Self { remaining, done }
    }
}

impl Drop for ProducerGuard {
    fn drop(&mut self) {
        if self.remaining.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.done.store(true, Ordering::Release);
        }
    }
}

fn spawn_reader<R: Read + Send + 'static>(
    reader: R,
    is_stderr: bool,
    sender: EventSender,
    control: Arc<RunControl>,
    guard: ProducerGuard,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let _guard = guard;
        let mut reader = BufReader::with_capacity(READER_BUFFER_BYTES, reader);
        let mut line = Vec::with_capacity(MAX_LINE_BYTES);
        loop {
            match read_line_bounded(&mut reader, MAX_LINE_BYTES, &mut line) {
                Ok(None) => break,
                Ok(Some(overflow)) => {
                    if overflow {
                        control.dropped.fetch_add(1, Ordering::AcqRel);
                    }
                    let text = String::from_utf8_lossy(&line).into_owned();
                    if is_stderr {
                        sender.send(ScriptEvent::Stderr(text));
                    } else {
                        sender.send(ScriptEvent::Stdout(text));
                    }
                }
                Err(_) => {
                    sender.send(ScriptEvent::Error("output stream read failed".to_owned()));
                    break;
                }
            }
        }
    })
}

fn spawn_waiter(
    mut child: Child,
    sender: EventSender,
    control: Arc<RunControl>,
    guard: ProducerGuard,
    stdout: JoinHandle<()>,
    stderr: JoinHandle<()>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let _guard = guard;
        let status = loop {
            #[cfg(unix)]
            let observed = {
                // Reaping and signaling are mutually exclusive. Until wait
                // succeeds the child PID cannot be allocated to another run.
                let mut tree = control
                    .tree
                    .lock()
                    .unwrap_or_else(|error| error.into_inner());
                let status = child.try_wait();
                if !matches!(status, Ok(None)) {
                    tree.close();
                }
                status
            };
            #[cfg(not(unix))]
            let observed = child.try_wait();
            match observed {
                Ok(Some(status)) => break Some(status),
                Ok(None) => thread::sleep(PROCESS_POLL_INTERVAL),
                Err(_) => break None,
            }
        };
        if let Some(status) = status
            && let Ok(mut slot) = control.exit_status.lock()
        {
            *slot = Some(status);
        }

        // Closing our job handle does not kill descendants; it only releases
        // the runner's control handle after the direct child has exited.
        #[cfg(not(unix))]
        control.close_tree();
        join_reader(stdout, &control);
        join_reader(stderr, &control);

        if control.cancel_requested.load(Ordering::Acquire) {
            sender.send_terminal(ScriptEvent::Killed);
        } else if let Some(status) = status {
            sender.send_terminal(ScriptEvent::Exited {
                code: status.code(),
            });
        } else {
            sender.send_terminal(ScriptEvent::Error("process wait failed".to_owned()));
        }

        if control.reader_detached.load(Ordering::Acquire) {
            sender.send(ScriptEvent::Error(
                "output readers did not reach EOF; a descendant may still hold the pipe".to_owned(),
            ));
        }

        if let Ok(mut at) = control.finished_at.lock() {
            *at = Some(Instant::now());
        }
        control.finished.store(true, Ordering::Release);
    })
}

fn join_reader(handle: JoinHandle<()>, control: &RunControl) {
    let deadline = Instant::now() + READER_JOIN_TIMEOUT;
    while !handle.is_finished() {
        if Instant::now() >= deadline {
            control.reader_detached.store(true, Ordering::Release);
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    let _ = handle.join();
}

fn wait_for_finished(control: &RunControl, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while !control.finished.load(Ordering::Acquire) {
        if Instant::now() >= deadline {
            return false;
        }
        thread::sleep(PROCESS_POLL_INTERVAL);
    }
    true
}

/// Reads one line into `out`, retaining at most `max` bytes.
///
/// Returns `Ok(None)` at end of stream, or `Ok(Some(overflow))` for a line.
/// `overflow` is true when the original line was longer than `max` and was
/// truncated. The trailing `\n` and optional `\r` are removed.
fn read_line_bounded<R: BufRead>(
    reader: &mut R,
    max: usize,
    out: &mut Vec<u8>,
) -> io::Result<Option<bool>> {
    out.clear();
    let mut overflow = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(if out.is_empty() && !overflow {
                None
            } else {
                Some(overflow)
            });
        }

        let newline = available.iter().position(|byte| *byte == b'\n');
        if let Some(position) = newline {
            let chunk_len = position;
            if out.len() < max {
                let take = chunk_len.min(max - out.len());
                out.extend_from_slice(&available[..take]);
                if take < chunk_len {
                    overflow = true;
                }
            } else if chunk_len > 0 {
                overflow = true;
            }
            reader.consume(position + 1);
            if out.last() == Some(&b'\r') {
                out.pop();
            }
            return Ok(Some(overflow));
        }

        let length = available.len();
        if out.len() < max {
            let take = length.min(max - out.len());
            out.extend_from_slice(&available[..take]);
            if take < length {
                overflow = true;
            }
        } else {
            overflow = true;
        }
        reader.consume(length);
    }
}

fn build_command(script: &Script) -> Command {
    let mut command = Command::new(&script.program);
    command
        .args(&script.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = &script.cwd {
        command.current_dir(cwd);
    }
    command.env_clear();
    for key in base_environment_allowlist() {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    for (key, value) in &script.env {
        command.env(key, value);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    command
}

/// Environment variables inherited by default, before script overrides.
#[must_use]
pub fn base_environment_allowlist() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        &[
            "PATH",
            "PATHEXT",
            "SystemRoot",
            "SystemDrive",
            "WINDIR",
            "TEMP",
            "TMP",
            "USERPROFILE",
            "HOMEDRIVE",
            "HOMEPATH",
            "APPDATA",
            "LOCALAPPDATA",
            "PROGRAMDATA",
            "PROGRAMFILES",
            "PROGRAMFILES(X86)",
            "PUBLIC",
            "COMSPEC",
            "NUMBER_OF_PROCESSORS",
            "PROCESSOR_ARCHITECTURE",
        ]
    }
    #[cfg(unix)]
    {
        &[
            "PATH", "HOME", "USER", "LOGNAME", "SHELL", "LANG", "LC_ALL", "LC_CTYPE", "TERM",
            "TMPDIR",
        ]
    }
    #[cfg(not(any(windows, unix)))]
    {
        &["PATH"]
    }
}

#[cfg(windows)]
mod platform {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::process::{Child, Command, Stdio};

    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
    };
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    use windows::core::PCWSTR;

    use super::{KillPath, RunControl};
    use std::sync::atomic::Ordering;

    #[derive(Debug)]
    pub(super) struct PlatformTree {
        job: Option<OwnedHandle>,
        assigned: bool,
    }

    impl PlatformTree {
        pub(super) fn new() -> Self {
            match unsafe { CreateJobObjectW(None, PCWSTR::null()) } {
                Ok(handle) => Self {
                    // SAFETY: CreateJobObjectW returned a valid, owned handle.
                    job: Some(unsafe { OwnedHandle::from_raw_handle(handle.0) }),
                    assigned: false,
                },
                Err(_) => Self {
                    job: None,
                    assigned: false,
                },
            }
        }

        pub(super) fn assign(&mut self, child: &Child) -> bool {
            let Some(job) = &self.job else {
                return false;
            };
            let process = HANDLE(child.as_raw_handle());
            // SAFETY: both handles are valid for the duration of the call.
            self.assigned =
                unsafe { AssignProcessToJobObject(HANDLE(job.as_raw_handle()), process) }.is_ok();
            self.assigned
        }

        pub(super) fn terminate(&mut self) -> bool {
            if !self.assigned {
                return false;
            }
            let Some(job) = &self.job else {
                return false;
            };
            // SAFETY: the job handle is valid and owned by this value.
            unsafe { TerminateJobObject(HANDLE(job.as_raw_handle()), 1) }.is_ok()
        }

        pub(super) fn close(&mut self) {
            self.job.take();
            self.assigned = false;
        }
    }

    pub(super) fn terminate_tree(control: &RunControl) -> KillPath {
        let job_killed = match control.tree.lock() {
            Ok(mut tree) => tree.terminate(),
            Err(_) => false,
        };
        if job_killed {
            return KillPath::WindowsJobObject;
        }

        let pid = control.pid.load(Ordering::Acquire);
        if taskkill(pid) {
            return KillPath::WindowsTaskkillFallback;
        }
        let _ = terminate_direct(pid);
        KillPath::WindowsDirectChild
    }

    fn taskkill(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|status| status.success())
            .unwrap_or(false)
    }

    fn terminate_direct(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        // SAFETY: OpenProcess returns an owned handle we close below.
        unsafe {
            match OpenProcess(PROCESS_TERMINATE, false, pid) {
                Ok(handle) => {
                    let terminated = TerminateProcess(handle, 1).is_ok();
                    let _ = CloseHandle(handle);
                    terminated
                }
                Err(_) => false,
            }
        }
    }
}

#[cfg(unix)]
mod platform {
    use std::process::Child;

    use super::{KillPath, RunControl};
    use std::sync::atomic::Ordering;

    #[derive(Debug)]
    pub(super) struct PlatformTree {
        pid: u32,
    }

    impl PlatformTree {
        pub(super) fn new() -> Self {
            Self { pid: 0 }
        }

        pub(super) fn assign(&mut self, child: &Child) -> bool {
            self.pid = child.id();
            self.pid != 0
        }

        pub(super) fn close(&mut self) {
            self.pid = 0;
        }
    }

    pub(super) fn terminate_tree(control: &RunControl) -> KillPath {
        // Hold the same guard used by try_wait for the entire grace period.
        // A leader which exits on SIGTERM remains unreaped until escalation,
        // so surviving members of its group can be signaled without PID reuse.
        let tree = control
            .tree
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(pid) = i32::try_from(tree.pid).ok().filter(|&pid| pid > 0) else {
            return KillPath::AlreadyExited;
        };
        if signal(-pid, SIGTERM) {
            control.cancel_requested.store(true, Ordering::Release);
            std::thread::sleep(TERM_GRACE);
            let _ = signal(-pid, SIGKILL);
            let _ = signal(pid, SIGKILL);
            return KillPath::UnixProcessGroup;
        }
        // A direct child that switched groups is still identified safely.
        if signal(pid, SIGTERM) {
            control.cancel_requested.store(true, Ordering::Release);
            std::thread::sleep(TERM_GRACE);
            let _ = signal(pid, SIGKILL);
        }
        KillPath::DirectChild
    }

    #[cfg(unix)]
    unsafe extern "C" {
        fn kill(pid: i32, signal: i32) -> i32;
    }

    const SIGKILL: i32 = 9;
    const SIGTERM: i32 = 15;
    const TERM_GRACE: std::time::Duration = std::time::Duration::from_millis(300);

    fn signal(pid: i32, sig: i32) -> bool {
        // SAFETY: the caller pins a known child identity under its reap mutex.
        unsafe { kill(pid, sig) == 0 }
    }
}

#[cfg(not(any(windows, unix)))]
mod platform {
    use std::process::Child;

    use super::{KillPath, RunControl};
    use std::sync::atomic::Ordering;

    #[derive(Debug)]
    pub(super) struct PlatformTree;

    impl PlatformTree {
        pub(super) fn new() -> Self {
            Self
        }

        pub(super) fn assign(&mut self, _child: &Child) -> bool {
            false
        }

        pub(super) fn close(&mut self) {}
    }

    pub(super) fn terminate_tree(_control: &RunControl) -> KillPath {
        KillPath::DirectChild
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ScriptId;

    fn script(id: &str, program: &str, args: &[&str]) -> Script {
        let mut script = Script::new(
            ScriptId::new(id).expect("script id"),
            format!("Script {id}"),
            program,
        )
        .expect("valid script");
        script.args = args.iter().map(|arg| (*arg).to_owned()).collect();
        script
    }

    fn collect_until_terminal(runner: &mut ScriptRunner, timeout: Duration) -> Vec<ScriptEvent> {
        let deadline = Instant::now() + timeout;
        let mut events = Vec::new();
        while Instant::now() < deadline {
            while let Some(event) = runner.try_recv() {
                let terminal = event.is_terminal();
                events.push(event);
                if terminal {
                    return events;
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("script did not finish in {timeout:?}; events: {events:?}");
    }

    fn collect_until_none(runner: &mut ScriptRunner, timeout: Duration) -> Vec<ScriptEvent> {
        let deadline = Instant::now() + timeout;
        let mut events = Vec::new();
        let mut idle = 0u8;
        loop {
            match runner.try_recv() {
                Some(event) => {
                    idle = 0;
                    events.push(event);
                }
                None if idle >= 2 || Instant::now() >= deadline => return events,
                None => {
                    idle += 1;
                    thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    #[test]
    fn line_reader_is_bounded_and_truncates_long_lines() {
        let long = "x".repeat(MAX_LINE_BYTES * 3);
        let data = format!("{long}\r\nshort\nlast");
        let mut reader = BufReader::new(std::io::Cursor::new(data.into_bytes()));
        let mut out = Vec::new();

        let overflow = read_line_bounded(&mut reader, MAX_LINE_BYTES, &mut out)
            .expect("read long line")
            .expect("line present");
        assert!(overflow);
        assert_eq!(out.len(), MAX_LINE_BYTES);

        let overflow = read_line_bounded(&mut reader, MAX_LINE_BYTES, &mut out)
            .expect("read short line")
            .expect("line present");
        assert!(!overflow);
        assert_eq!(out, b"short");

        let overflow = read_line_bounded(&mut reader, MAX_LINE_BYTES, &mut out)
            .expect("read final line")
            .expect("line present");
        assert!(!overflow);
        assert_eq!(out, b"last");

        assert!(
            read_line_bounded(&mut reader, MAX_LINE_BYTES, &mut out)
                .expect("read eof")
                .is_none()
        );
    }

    #[test]
    fn runner_rejects_more_than_the_concurrency_limit() {
        let mut runner = ScriptRunner::with_limits(1, 8);
        #[cfg(windows)]
        let long = script("long", "cmd", &["/C", "ping -n 30 127.0.0.1 >NUL"]);
        #[cfg(unix)]
        let long = script("long", "/bin/sh", &["-c", "sleep 30"]);

        let first = runner.start(&long).expect("first run");
        assert!(runner.running(first));
        assert!(matches!(
            runner.start(&long),
            Err(ScriptError::RunnerCapacity { limit: 1 })
        ));
        assert!(runner.cancel(first).unwrap());
        let _ = collect_until_none(&mut runner, Duration::from_secs(5));
    }

    #[cfg(windows)]
    #[test]
    fn short_lived_process_streams_both_outputs_and_exit_code() {
        let mut runner = ScriptRunner::new();
        let value = script(
            "echo",
            "cmd",
            &["/C", "echo out & echo err 1>&2 & exit /B 7"],
        );
        let run = runner.start(&value).expect("start");
        let events = collect_until_terminal(&mut runner, Duration::from_secs(15));

        assert!(
            events
                .iter()
                .any(|event| matches!(event, ScriptEvent::Stdout(text) if text.trim() == "out")),
            "stdout missing: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ScriptEvent::Stderr(text) if text.trim() == "err")),
            "stderr missing: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ScriptEvent::Exited { code: Some(7) })),
            "exit code missing: {events:?}"
        );
        assert!(!runner.running(run));
    }

    #[cfg(unix)]
    #[test]
    fn short_lived_process_streams_both_outputs_and_exit_code() {
        let mut runner = ScriptRunner::new();
        let value = script(
            "echo",
            "/bin/sh",
            &["-c", "printf 'out\\n'; printf 'err\\n' 1>&2; exit 7"],
        );
        let run = runner.start(&value).expect("start");
        let events = collect_until_terminal(&mut runner, Duration::from_secs(15));

        assert!(
            events
                .iter()
                .any(|event| matches!(event, ScriptEvent::Stdout(text) if text.trim() == "out")),
            "stdout missing: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ScriptEvent::Stderr(text) if text.trim() == "err")),
            "stderr missing: {events:?}"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ScriptEvent::Exited { code: Some(7) })),
            "exit code missing: {events:?}"
        );
        assert!(!runner.running(run));
    }

    #[cfg(windows)]
    #[test]
    fn terminal_event_is_delivered_even_when_the_queue_is_full() {
        let mut runner = ScriptRunner::with_limits(1, 1);
        let value = script(
            "full",
            "cmd",
            &["/C", "echo one & echo two & echo three & echo four"],
        );
        let run = runner.start(&value).expect("start");

        let deadline = Instant::now() + Duration::from_secs(15);
        while runner.running(run) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(!runner.running(run), "run did not finish");

        let events = collect_until_terminal(&mut runner, Duration::from_secs(5));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ScriptEvent::Exited { .. })),
            "terminal event was lost with a full queue: {events:?}"
        );
    }

    #[cfg(windows)]
    #[test]
    fn fast_producer_is_bounded_and_reports_truncation() {
        let mut runner = ScriptRunner::with_limits(2, 8);
        let value = script(
            "flood",
            "cmd",
            &["/C", "for /L %i in (1,1,50000) do @echo line%i"],
        );
        runner.start(&value).expect("start");

        // Deliberately do not consume while the producer fills the queue.
        thread::sleep(Duration::from_millis(400));

        let mut events = Vec::new();
        let mut stdout_lines = 0usize;
        let mut truncated = 0u64;
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            match runner.try_recv() {
                Some(event) => {
                    match &event {
                        ScriptEvent::Stdout(_) => stdout_lines += 1,
                        ScriptEvent::Truncated { dropped } => truncated += *dropped,
                        _ => {}
                    }
                    let terminal = event.is_terminal();
                    events.push(event);
                    if terminal {
                        break;
                    }
                }
                None if Instant::now() >= deadline => {
                    panic!("flood script did not finish; events: {events:?}")
                }
                None => thread::sleep(Duration::from_millis(10)),
            }
        }
        for event in collect_until_none(&mut runner, Duration::from_secs(2)) {
            if let ScriptEvent::Truncated { dropped } = event {
                truncated += dropped;
            }
        }

        assert!(truncated > 0, "expected a truncation report: {events:?}");
        assert!(
            stdout_lines <= 5000,
            "output was not bounded: {stdout_lines} lines"
        );
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ScriptEvent::Exited { .. })),
            "missing Exited: {events:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn cancellation_grants_term_trap_and_closes_descendant_pipes() {
        let mut runner = ScriptRunner::new();
        let value = script(
            "tree",
            "/bin/sh",
            &[
                "-c",
                concat!(
                    "trap 'echo term-received; exit 0' TERM; ",
                    "(trap '' TERM; echo ready; while :; do sleep 1; done) & wait",
                ),
            ],
        );
        let run = runner.start(&value).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if matches!(runner.try_recv(), Some(ScriptEvent::Stdout(text)) if text.trim() == "ready")
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "script did not announce readiness"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let report = runner.cancel_with_report(run).unwrap().unwrap();
        assert_eq!(report.kill_path, KillPath::UnixProcessGroup);
        assert!(report.direct_child_exited);
        let events = collect_until_none(&mut runner, Duration::from_secs(2));
        assert!(events.iter().any(|event| {
            matches!(event, ScriptEvent::Stdout(text) if text.trim() == "term-received")
        }));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ScriptEvent::Killed))
        );
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, ScriptEvent::Error(_)))
        );
    }

    #[cfg(windows)]
    #[test]
    fn cancel_kills_the_direct_child_and_grandchild() {
        let mut runner = ScriptRunner::new();
        let command = concat!(
            "$p = Start-Process -FilePath (Join-Path $env:SystemRoot 'System32\\ping.exe') ",
            "-ArgumentList '-n','120','127.0.0.1' -PassThru -WindowStyle Hidden; ",
            "[Console]::Out.WriteLine($p.Id); [Console]::Out.Flush(); Wait-Process -Id $p.Id",
        );
        let value = script(
            "tree",
            "powershell.exe",
            &[
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-Command",
                command,
            ],
        );
        let run = runner.start(&value).expect("start");
        let direct_pid = runner.pid(run).expect("direct pid");

        // Cold PowerShell startup plus EDR scanning can take well over 20 s on a
        // shared CI runner, so keep the bound generous but finite.
        let grandchild_pid = wait_for_output_pid(&mut runner, Duration::from_secs(60));
        assert_ne!(direct_pid, grandchild_pid);
        assert!(process_is_alive(direct_pid), "direct child should be alive");
        assert!(
            process_is_alive(grandchild_pid),
            "grandchild should be alive"
        );

        let report = runner
            .cancel_with_report(run)
            .expect("cancel")
            .expect("running run");
        assert!(report.direct_child_exited, "direct child did not exit");
        assert_eq!(
            report.kill_path,
            KillPath::WindowsJobObject,
            "normal Windows CI must use the job object path"
        );
        assert!(!runner.running(run));

        assert!(
            wait_until_dead(direct_pid, Duration::from_secs(10)),
            "direct child {direct_pid} survived cancellation"
        );
        assert!(
            wait_until_dead(grandchild_pid, Duration::from_secs(10)),
            "grandchild {grandchild_pid} survived cancellation (path {:?})",
            report.kill_path
        );

        let events = collect_until_none(&mut runner, Duration::from_secs(5));
        assert!(
            events
                .iter()
                .any(|event| matches!(event, ScriptEvent::Killed)),
            "missing Killed event: {events:?}"
        );
    }

    #[cfg(windows)]
    fn wait_for_output_pid(runner: &mut ScriptRunner, timeout: Duration) -> u32 {
        let deadline = Instant::now() + timeout;
        let mut events = Vec::new();
        while Instant::now() < deadline {
            while let Some(event) = runner.try_recv() {
                if let ScriptEvent::Stdout(text) = &event
                    && let Ok(pid) = text.trim().parse::<u32>()
                {
                    return pid;
                }
                let terminal = event.is_terminal();
                events.push(event);
                if terminal {
                    panic!("script exited before reporting a child pid: {events:?}");
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("timed out waiting for child pid; events: {events:?}");
    }

    #[cfg(windows)]
    fn process_is_alive(pid: u32) -> bool {
        let filter = format!("PID eq {pid}");
        let Ok(output) = Command::new("tasklist")
            .args(["/FI", &filter, "/NH", "/FO", "CSV"])
            .output()
        else {
            return false;
        };
        String::from_utf8_lossy(&output.stdout).contains(&format!("\"{pid}\""))
    }

    #[cfg(windows)]
    fn wait_until_dead(pid: u32, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if !process_is_alive(pid) {
                return true;
            }
            thread::sleep(Duration::from_millis(50));
        }
        !process_is_alive(pid)
    }
}
