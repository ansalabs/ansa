# Desktop feature support and verification

Windows is ANSA’s most complete desktop integration. Phase 2 adds native
Accessibility window operations on macOS, expands the X11 window command
catalog, adds checked snippet insertion paths, and implements Sway IPC and
Wayland foreign-toplevel integrations. These changes build on Phase 1 rich
clipboard capture and replay.
The Linux desktop application, X11 window management, X11 insertion, Wayland
clipboard and nested-Sway window routes have since been built and exercised
under WSL 2; physical macOS and Linux desktop acceptance remains open.

## Feature support

**Accepted** = previous Windows hardware evidence for that feature, with its
documented limits. **WSL tested** = built and exercised as a native Linux
application under WSL 2 with the scripts in
[`scripts/linux`](../scripts/linux); this is Linux runtime evidence, not
physical-hardware acceptance. **Native API tested** = exercised an OS API in an
automated test; does not imply file-manager acceptance. **Pending** = implemented,
desktop acceptance pending. **Compile only** = target type-check evidence for
the platform layer; does not imply a runnable desktop build. **Partial** =
restricted implementation, as described below. **Integration** = needs a
compositor adapter or service, which is not shipped. **Unsupported** = the
general platform API does not provide the required operation. **Not implemented**
= ANSA does not provide the feature.

| Feature | Windows | macOS | Linux X11 | KDE Plasma Wayland | GNOME Wayland | Hyprland | Sway | Generic Wayland |
|---|---|---|---|---|---|---|---|---|
| Search, ranking, shared settings and editors | Accepted | Pending | WSL tested: launcher search, feature views, nested settings navigation | Pending | Pending | Pending | WSL tested: native startup; full UI journeys pending | Pending beyond nested Sway startup evidence |
| App discovery and launch | Accepted, classic/packaged launch | Pending, bundles and existing LaunchServices support | WSL tested, XDG desktop entries | Pending, XDG | Pending, XDG | Pending, XDG | Pending, shared XDG backend | Pending, shared XDG backend |
| Application artwork | Accepted, ICO; some packaged apps use fallback | Pending, ICNS | WSL tested, XDG theme icons | Pending, XDG theme PNG | Pending, XDG theme PNG | Pending, XDG theme PNG | Pending, shared XDG artwork | Pending, shared XDG artwork |
| Clipboard text capture/replay | Accepted | Pending, AppKit | WSL tested, local X11 + XFixes | Pending if data control is exposed | Pending if data control is exposed | Pending if data control is exposed | WSL tested, `wlr-data-control` | WSL tested, `wlr-data-control` |
| Clipboard image capture/replay | Accepted, PNG and DIB variants | Pending, PNG/TIFF/JPEG capture, PNG replay | WSL tested, encoded images | Pending if data control is exposed | Pending if data control is exposed | Pending if data control is exposed | WSL tested, PNG | WSL tested, PNG |
| Clipboard file-list capture | Accepted, CF_HDROP | Pending, local file URLs | WSL tested, URI and GNOME file selections | Pending if data control is exposed | Pending if data control is exposed | Pending if data control is exposed | WSL tested, URI list | WSL tested, URI list |
| Clipboard file-list replay | Native API tested: shell parses CF_HDROP; Explorer pending | Pending, per-item file URLs | WSL tested, URI list and GNOME/KDE copy formats | Pending if data control is exposed | Pending if data control is exposed | Pending if data control is exposed | WSL tested, URI list | WSL tested, URI list |
| Snippet expansion / copy | Accepted shared placeholders | Pending | WSL tested | Pending; copy | Pending; copy | Pending; copy | WSL tested; copy | WSL tested; copy |
| Automatic text snippet insertion | Partial, paste dispatch unverified | Compile only, editable AX controls; optional readback | WSL tested, checked XTest dispatch; insertion reported unverified | Integration / authorization | Integration / authorization | Integration / authorization | Integration / authorization | Unsupported without an authorized input route |
| Temporary clipboard restoration for insertion | Not implemented | AX insertion leaves the pasteboard untouched | WSL tested, conditional restore; newer copy preserved | Not implemented | Not implemented | Not implemented | Not implemented | Not implemented |
| Switch Windows | Partial hardware evidence; redesigned UI, icons and actions | Compile only, retained AX identities, exact focus readback | WSL tested: managed list, exact activation (Openbox) | Requires the foreign-toplevel protocol or a KWin integration | Requires the foreign-toplevel protocol or a GNOME integration | Works only if the compositor exposes the supported foreign-toplevel protocol | WSL tested: IPC enumeration and exact focus | WSL tested: `wlr-foreign-toplevel`; one seat for focus |
| Fractional layouts, directional placement, Center, Grow/Shrink | Partial hardware evidence; modern catalog | Compile only, AX geometry | WSL tested: all families, Center, Grow/Shrink, directional moves | Integration | Integration | Integration | Integration; floating-container policy needed | Unsupported for general arbitrary-window geometry |
| Native minimize, maximize, restore | Partial hardware evidence | Partial, AX minimize/restore and work-area fill | WSL tested: ICCCM minimize, EWMH maximize/restore/fullscreen | Protocol-dependent | Protocol-dependent | Protocol-dependent | Sway IPC route is list/focus only | WSL tested: `wlr-foreign-toplevel` state |
| Always on Top / Close / fullscreen | Partial hardware evidence for topmost/close; general fullscreen unsupported | Partial, AX close/fullscreen; no generic topmost | WSL tested: topmost, fullscreen, cooperative close | Integration | Integration | Integration | Integration | Protocol-dependent; not verified |
| Monitor discovery and movement | Partial hardware evidence; mixed DPI/multi-monitor pending | Compile only, AppKit visible work areas and AX movement | WSL tested with one RandR output and EWMH work area; multi-monitor pending | Integration | Integration | Integration | WSL tested: output discovery and labels | No general foreign-window placement API |
| Virtual desktops/workspaces | Unsupported for the full workflow via documented Windows APIs | Unsupported for arbitrary Spaces via public APIs | WSL tested: named workspace picker, current workspace, switch and move with separate `_NET_CURRENT_DESKTOP` / `_NET_WM_DESKTOP` readback | Integration | Integration | Integration | Integration | Protocol-dependent |
| Placement history, cycling and configurable gaps | Implemented; broader hardware coverage pending | Partial, shared history and persisted preferences | WSL tested: undo, cycling, gaps | Integration | Integration | Integration | Integration | Unsupported without geometry backend |
| Custom commands, saved layouts, grid picker, Window Management settings | Implemented; multi-display/layout acceptance pending | Partial, contextual grid, save/apply presets and layouts, gap presets/cycling/display scaling; advanced editors incomplete | Partial: contextual grid, preset and layout workflows exist; nested settings navigation was exercised, advanced editor workflows are pending | Integration | Integration | Integration | Integration | Unsupported without geometry backend |
| Launcher global shortcut | Implemented | Compile only, Carbon | WSL tested: Ctrl+Space summon/toggle, root Escape, retained XID and checked focus return via synthetic XTest | Integration; no portal client | Integration; no portal client | Integration; no compositor binding adapter | Integration; no compositor binding adapter | Integration where GlobalShortcuts is available |
| Per-command global hotkeys | Implemented; physical-key delivery acceptance pending | Partial, persisted bindings loaded; editor and physical acceptance pending | X11 grab layer tested for synthetic delivery, conflict detection, remapping and release; persisted bindings load, per-command UI and physical acceptance pending | Integration | Integration | Integration | Integration | Integration |
| Script execution and cancellation | Automated process-tree tests | Compile only, Unix process group SIGTERM and escalation | WSL tested: SIGTERM grace, group cancellation, bounded pipes | WSL tested | WSL tested | WSL tested | WSL tested | WSL tested |
| Signed/release packaging | Release gate open | No signed/notarized universal app distribution in tree | No distro packages in tree | Same Linux build | Same Linux build | Same Linux build | Same Linux build | Same Linux build |

Windows hardware evidence is scoped by the [Windows window management record](alpha/window-management.md#verification-and-limits)
and the [acceptance ledger](platform-batch-acceptance.md). Clipboard and
window behavior should be tested independently of GPUI startup.

## Installation and permissions

Build from source with the pinned Rust toolchain and the platform dependencies
in [the build guide](build/README.md) and [CI](../.github/workflows/ci.yml):

```sh
cargo build --locked -p ansa-desktop
cargo run --locked -p ansa-desktop
```

- **macOS:** use Xcode Command Line Tools and run in a logged-in graphical
  session. The repo does not publish a signed/notarized `.app`; OS minimum,
  Apple Silicon and Intel release acceptance remain open. Grant
  **System Settings → Privacy & Security → Accessibility** for window actions
  and direct editing of a captured snippet destination. ANSA checks permission
  without prompting. Clipboard read/write uses AppKit independently.
  Clipboard privacy decisions remain under OS control. The existing Carbon
  summon shortcut does not require Input Monitoring; confirm conflicts in the
  launcher’s shortcut status.
- **Linux X11:** run under a local authenticated X11 session with a regular
  `XAUTHORITY` file and XFixes for Clipboard History. The launcher shortcut
  uses XKB and local passive grabs. Resolve an existing desktop binding if
  registration reports a conflict. TCP-forwarded X11 is outside the new
  placement adapter’s scope.
  Ctrl+Space toggles the retained launcher when focused. Root Escape
  minimizes it; clipboard insertion and window commands dismiss it before
  the native action. Minimize and Close omit explicit focus restoration.
  On EWMH desktops that advertise multiple workspaces, **Switch to Workspace**
  changes the current workspace, and **Move Window to Workspace** moves the
  captured or selected window without changing the current workspace. The
  picker shows the WM's names and their ordinal positions; the current
  workspace is marked. Next/Previous workspace commands wrap in native order.
  Summoning ANSA after switching follows the current workspace before activation.
- **KDE and GNOME Wayland:** ANSA can use an advertised data-control backend
  for Clipboard History. There is no KWin script or GNOME Shell extension to
  install. Window support requires the foreign-toplevel protocol below;
  compositor-managed shortcuts are unavailable.
- **Sway:** Switch Windows uses the user-owned `SWAYSOCK` for a bounded window
  tree read and a checked numeric container focus request. It leaves tiling
  and configuration alone. Clipboard uses the separate protocol probe.
- **Hyprland:** clipboard and Switch Windows use their protocol probes.
  Hyprland-specific IPC and compositor bindings are not connected.
- **Generic Wayland:** ANSA detects Wayland before considering X11, including
  when XWayland sets `DISPLAY`. Clipboard History requires a separate usable
  socket, a single seat, and `ext-data-control-v1` or `zwlr-data-control-v1`
  exposed to the ANSA client. Protocol availability depends on the compositor
  version, session policy, and sandbox; the desktop name is not evidence.
  Clipboard History reports unavailable if the probe fails. No helper is
  installed, and XWayland is not substituted for native Wayland.
  Switch Windows binds `zwlr_foreign_toplevel_manager_v1` when advertised.
  It retains the compositor's per-window objects, checks state readback, and
  uses a single advertised seat for activation. Geometry and process IDs are
  absent from this protocol; `ext-foreign-toplevel-list` alone is insufficient
  for activation and is not implemented.
  The GPUI renderer checks its required Wayland globals before opening the
  window on a named socket. Where XWayland is used for rendering, the Wayland
  desktop integration still needs its own usable Wayland socket and protocols.
  See the [WSL graphics observations](build/linux-wsl.md#x11-launcher-and-wslg-follow-up).
- **Private storage:** use a working Keychain or Secret Service for persistent
  sealed history on Unix. See the [vault platform record](../crates/vault/PLATFORM-VALIDATION.md)
  for backend status. Denial of clipboard, window, or shortcut access leaves
  unrelated launcher features usable.

## Clipboard and placement behavior

- History uses the same sealed records, exclusions, quotas and thumbnail UI
  across platforms. Link previews do not send URLs or fetch artwork. Native
  replay marks its offers to prevent them from reappearing as new captures.
- PNG bytes are retained. Supported TIFF/JPEG images on Unix are decoded
  under size limits and normalized to PNG. File selections take precedence
  over images, then text. Unsupported encodings, remote URLs, file promises,
  and mixed local/remote file selections are not accepted. File replay sends
  references using copy semantics; the receiving file manager decides whether
  a source still exists and whether copying it to the destination is allowed.
- X11 and Wayland serve selection data while ANSA owns it. Linux payloads
  may be lost on quit if the desktop has no clipboard manager keeping the
  data. The X11 owner does not implement `SAVE_TARGETS` or `MULTIPLE`.
  Native Wayland and XWayland receivers need separate acceptance.
- On macOS or X11, summon ANSA while the desired window is active, then run a
  command such as **Left Half** or **Move to Next Display**. Switch Windows also
  offers contextual actions and a 6×4 grid for a selected window. ANSA checks
  exact AX identity or X11 window ID, process start time and class, then reads
  back the requested change. X11 clears maximization before normal geometry
  where the WM permits it; minimized and fullscreen windows may need explicit
  restore. Saved layouts match open windows by application and title and skip
  ambiguous matches on Unix. A grid selection can become a custom command.
  Unix Window Management Settings offers uniform gap presets, cycling and
  monitor scaling. Editing per-edge gaps and saved layouts remains a Windows
  feature.
- A focused app without a usable, local `_NET_WM_PID` cannot be a captured X11
  placement target. X11 metadata is a hint and exact same-process window-ID
  reuse is not detectable by this snapshot. Usable display geometry clips RandR
  monitors to the window workspace’s `_NET_WORKAREA`; it does not calculate
  every panel’s per-monitor struts. The window manager can adjust a request or
  refuse it, especially for tiled or fixed-size windows.
- **Switch Windows** shares the renderer, fuzzy list, and display/state labels.
  Linux matches desktop-entry IDs for artwork. Unix also uses an unambiguous
  catalog label, with a semantic fallback otherwise. Unix lists put the observed
  focused row first; full recent-window tracking is not ported.
- The Windows checked insertion flow distinguishes clipboard conflicts from
  a retained copy and reports a dispatched paste as unverified. It does
  not snapshot and restore arbitrary prior native representations.
- On macOS, a snippet can replace the selection of a captured AX-editable
  control after rechecking the focus, control and selection. ANSA reports
  verification only when the resulting range and caret can be read back.
  Unsupported controls use the separate **Copy Snippet** action.
- On X11, a reported shortcut dispatch is distinct from app insertion.
  Restoration requires a bounded snapshot of supported targets and a text
  transfer to the destination X client. Before restoring, ANSA compares
  clipboard ownership and the XFixes generation under a server grab. A newer
  selection wins; a timeout, unsupported snapshot, or unmatched delivery can
  leave the snippet available for manual paste.

## Verification and remaining acceptance

- In Phase 1 on Windows, the desktop build and workspace Clippy passed. The workspace
  suite reported 962 passes and 10 ignored entries, including a passing
  `DragQueryFileW` check of the Unicode file-list block. The opt-in WinForms
  placement/cycle/restore/close test passed with real test-owned windows.
  The desktop interaction smoke passed 97 synthetic stages. File Explorer
  replay was not run with this change.
- Phase 2 on Windows: 963 passing workspace test reports, 10 ignored, and
  workspace Clippy passed. The opt-in WinForms placement fixture passed with
  test-owned windows. Separately, all 97 synthetic interaction stages passed;
  they do not exercise native hotkey delivery or snippet dispatch.
- **WSL 2 native Linux run.** Ubuntu 24.04.5 on the WSL 2 kernel built the real
  GPUI `ansa-desktop` binary with the pinned `1.99.1` toolchain, passed
  `cargo fmt --check`, workspace Clippy with `-D warnings`, and the full
  workspace test suite. The isolated Xvfb clipboard fixtures, ten Openbox EWMH
  window-management fixtures, two nested-Sway window routes and the Unix
  script tests passed natively. See the
  [WSL record](build/linux-wsl.md) for commands and results. These runs used
  `Xvfb`, `Openbox`, headless `Sway` and WSLg, not physical hardware.
- **WSLg.** GPUI 0.2.2 binds `wl_compositor` 6 and `xdg_wm_base` 2; WSLg's
  Weston advertises `wl_compositor` 4 and `xdg_wm_base` 1, so the Wayland
  backend panics with `UnsupportedVersion`. The X11/XWayland backend passes the
  startup smoke. WSLg also renders only the first GPUI launch after a VM boot
  on this host; `wsl --shutdown` restores it. Both are WSLg environment
  restrictions, not ANSA defects. WSLg advertises no data-control or
  foreign-toplevel global.
- The isolated macOS pasteboard replay fixture remains opt-in and unrun here.
- No physical macOS or Linux desktop session is attached to this host. Cross-
  target checks of `ansa-clipboard`, `ansa-platform-api`, `ansa-alpha` and
  `ansa-scripts` remain compile evidence only; `ansa-alpha` used SQLite's
  linked-library configuration to avoid bundled SQLite, and full GPUI
  cross-checks stopped in `ring` without target C compilers.
- On a disposable macOS account, test Unicode text, transparent PNG, TIFF,
  JPEG, and multi-file/folder replay in Finder, Preview, Safari, Chromium,
  TextEdit, Notes, a native image editor and Electron. Run the isolated
  `native_macos_replay_on_unique_pasteboard` fixture. Exercise pasteboard
  access denied/revoked, Accessibility denial, duplicate titles, changing
  the focused control, fullscreen transitions, and mixed display coordinates.
- The Xvfb and Openbox fixtures now cover ICCCM INCR, conditional restoration,
  fractional families, Center, Grow/Shrink, directional moves, maximize,
  minimize, restore, fullscreen, topmost, close, workspace moves, undo, gaps,
  cycling, identical titles, fixed-size windows, destroyed targets and frame
  extents. Remaining desktop work is GTK/Qt/Nautilus/Dolphin/Thunar/Firefox/
  Chromium/Electron on physical Xfce, GNOME/KDE X11 and tiling WMs, plus
  multi-monitor, mixed-DPI and per-monitor struts.
- Nested headless Sway exercised Sway IPC and `wlr-foreign-toplevel-management`
  against a real `foot` client, including focus and closure. Physical
  multi-output, floating-window policy, compositor restart and shortcut policy
  remain open. KDE Plasma, GNOME Shell and Hyprland were not installed: their
  session services and DRM requirements are not reliable inside WSL and belong
  in a VM or compositor-specific CI runner.
- On each Wayland desktop in the matrix, record compositor/version, advertised
  protocol and seat count. Test text, transparent images, and ordered
  multi-file paths with Unicode and spaces across native and XWayland apps.
  Where `wlr-foreign-toplevel-management` is advertised, verify exact activation,
  minimize/maximize/restore, closed-handle invalidation, and multi-seat denial.
  On a disposable session, run `cargo test -p ansa-clipboard --lib --locked
  native_wayland_replay_round_trip -- --ignored` for the raw protocol path.
  Test a compositor that withholds data control and one with a disconnected
  source; confirm the displayed failure and no XWayland substitution.
- In Windows File Explorer, copy files and folders, replay via history after
  copying unrelated text, and paste into a different test directory. Compare
  the results and confirm the originals stay in place. Check clipboard
  conflicts during a snippet request, and distinguish dispatch from insertion.
- Unix script execution and cancellation now pass natively, including a 300 ms
  `SIGTERM` grace, group kill escalation and descendant pipe closure. Automatic
  timeouts and cleanup of escaped descendants after the group leader is reaped
  remain open. Run physical mixed-DPI and multi-display scenarios separately
  from virtual sessions.

References: [Apple NSPasteboard](https://developer.apple.com/documentation/appkit/nspasteboard),
[Apple Accessibility](https://developer.apple.com/documentation/applicationservices/axuielement_h),
[EWMH](https://specifications.freedesktop.org/wm-spec/latest-single/),
[Sway IPC](https://man.archlinux.org/man/sway-ipc.7.en),
[WLR foreign toplevel](https://wayland.app/protocols/wlr-foreign-toplevel-management-unstable-v1),
[Wayland data control](https://wayland.app/protocols/ext-data-control-v1),
and [Win32 shell clipboard formats](https://learn.microsoft.com/en-us/windows/win32/shell/clipboard#cf_hdrop).
