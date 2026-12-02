# Window Management on Windows

For the macOS, X11 and Sway window-management support and acceptance gates, see the
[desktop support matrix](../platform-parity.md#feature-support).

Focus an application, summon ANSA, then search for a command such as **Left Half**, **Maximize**, or **Top Left Quarter**. Enter applies it to the application that was active before summon. **Window Management** browses the catalog by family. **Switch Windows** is a separate application-window picker; its Ctrl+K panel can apply the same layouts to the selected window.

## Command catalog

| Family | Commands |
| --- | --- |
| Halves | Left Half, Right Half, Top Half, Bottom Half |
| Thirds | First Third, Center Third, Last Third, First Two Thirds, Last Two Thirds, Top Third, Middle Third, Bottom Third, Top Two Thirds, Bottom Two Thirds |
| Quarters | Top Left Quarter, Top Right Quarter, Bottom Left Quarter, Bottom Right Quarter |
| Fourths | First Fourth, Second Fourth, Third Fourth, Last Fourth |
| Sixths | Top Left Sixth, Top Center Sixth, Top Right Sixth, Bottom Left Sixth, Bottom Center Sixth, Bottom Right Sixth |
| Size and position | Maximize, Almost Maximize, Reasonable Size, Maximize Height, Maximize Width, Center, Larger, Smaller, Restore Previous Size and Position, Resize Window, Move Window |
| Directional | Move Left, Move Right, Move Up, Move Down, Move to Top Left, Move to Top Right, Move to Bottom Left, Move to Bottom Right |
| State | Minimize Window, Restore Window, Toggle Maximize, Toggle Always on Top, Close Window |
| Displays | Move to Next Display, Move to Previous Display, Move to Display, Minimize Windows on This Display |
| Navigation | Switch Windows, Focus Next/Previous Window, Focus Next/Previous App Window |
| Presets and layouts | Toggle Window Grid, Create/Manage Window Management Commands, Create/Manage Window Layouts, Save Current Window Layout |
| Settings | Window Management Settings; Ctrl+K on a command for aliases, hotkeys, favorites, and duplication of fixed layouts |

Switch Windows lists the previously focused window first, then sorts by application, title and window identity. Hidden, owned utility, cloaked, and ANSA windows are excluded. Minimized applications remain eligible. Display traversal sorts work areas by desktop X and then Y, with wraparound. The display picker reports the Win32 device name and monitor resolution.

## Presets, layouts, and settings

- For custom geometry use `x, y, width, height` as percentages, or append `px` to use physical pixels. X/Y offsets are relative to the selected anchor. Use the target window’s display or select a connected display, and choose whether the preset uses gaps. The editor shows a live preview without moving the target.
- **Save Current Window Layout** captures eligible normal and maximized windows. Edit the title match, geometry or display work area for each entry. A blank title matches any unused window belonging to the application. A missing app launches only if an absolute executable path is configured and no window for that app is already open. Launch waits are bounded; verified results and partial failures are reported separately.
- The grid is a six-column, four-row picker inside ANSA. Use arrows to select a cell, Shift+arrows or two clicks to extend the selection, and Enter to apply it. Escape cancels. Hover has no placement side effect.
- Settings include separate horizontal/vertical interior and screen gaps, resize and movement steps, adjustable Almost Maximize and Reasonable Size dimensions, fractional or display cycling, and optional scaling when moving across displays. Native Maximize remains a distinct Windows operation.
- In the editors, Tab moves between fields, Alt+1–4 toggles visible options, and Alt+R records a shortcut. In a saved layout, Alt+Up/Down selects an entry, Alt+A adds open windows, and Alt+Delete removes the selected entry.
- Command preferences and user layouts use a revisioned local record. No window-operation hotkeys are assigned by default. Windows registration failures surface in the command editor or as a transient notice on summon.

## Implementation

| Location | Responsibility |
| --- | --- |
| `crates/platform-api/src/window/management.rs` | Stable command definitions, normalized edges, gap calculations, custom placement geometry and icon previews |
| `crates/platform-api/src/window/management/windows.rs` | Target dispatch, monitor selection, cycling and bounded per-window placement history |
| `crates/platform-windows/src/window/management.rs` | Documented Win32 requests and verification, per-monitor physical pixel scope, DWM frame bounds, native placement restore |
| `crates/platform-windows/src/focus/` and `crates/platform-windows/src/window.rs` | Foreground identity capture, enumeration and monitor metadata |
| `crates/alpha/src/window_provider.rs` and `crates/alpha/src/window_settings.rs` | Search registration, revisioned preferences, and saved layouts |
| `crates/ui-gpui/src/window_surface.rs`, `window_editor.rs`, and `views/windows.rs` | Catalog, Switch Windows, action picker, editors, and keyboard routing |
| `crates/ui-gpui/src/result_presentation.rs` and `visual.rs` | Semantic artwork and primary action labels |

The launcher takes a target snapshot before it activates. Operations recheck the handle, process creation time and window thread, and check whether the window still qualifies. Native actions report observed results; Close sends `WM_CLOSE` and leaves any save prompt to the application. Geometry work and application enumeration run off the rendering path.

## Verification and limits

- `cargo test --workspace --locked --offline`
- `cargo clippy --workspace --all-targets --locked --offline -- -D warnings`
- `cargo test --locked --offline -p ansa-platform-api --test window_management_native -- --ignored --nocapture --test-threads=1`
- `ansa-desktop --interaction-smoke-test`

The opt-in Windows probes exercise live Notepad, Calculator, and test-owned resizable and fixed-size WinForms windows. The background test runner could not activate the inbox applications; those probes used their explicitly captured targets. Render captures use synthetic window records and cached native executable artwork. Physical multi-monitor and mixed-DPI configurations, hardware hotkey delivery, and activation from a foreground launcher still need live coverage.

Windows restricts foreground activation and control of elevated or unresponsive apps. Some applications impose minimum sizes or otherwise adjust placements. ANSA reports those outcomes rather than forcing them. The HWND checks cannot distinguish an exact handle reuse by the same still-running process and thread after the Windows handle generation wraps. Saved monitor assignments use work-area coordinates; an unavailable or changed display is reported rather than silently remapped.

No fullscreen or virtual-desktop commands are registered. Windows has no general documented fullscreen toggle for other apps. `IVirtualDesktopManager` can query membership or request a move to a known desktop ID; it does not provide the stable enumeration, creation and switching API this workflow would require. ANSA does not use undocumented shell interfaces to fill that gap. Native executable icon extraction may fall back to a semantic icon for some hosted or packaged windows.

## Windows screenshots

[Catalog](screenshots/window-management/window-management-catalog.png) ·
[Switch Windows](screenshots/window-management/window-switch.png) ·
[Actions](screenshots/window-management/window-actions.png) ·
[Layout picker](screenshots/window-management/window-layout-picker.png) ·
[Custom command editor](screenshots/window-management/window-custom-editor.png) ·
[Saved layout editor](screenshots/window-management/window-saved-layout-editor.png)
