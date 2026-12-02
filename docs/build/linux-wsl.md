# Native Linux development and testing in WSL 2

This record explains how ANSA is built and exercised as a real Linux desktop
application on a Windows development host, without a separate physical Linux
machine. A WSL run is Linux runtime evidence; it is not physical-hardware or
compositor acceptance.

## Environment

| Item | Value |
|---|---|
| Windows | Windows 11 `10.0.26300` |
| WSL | 3.0.5.0, default version 2 |
| WSL kernel | `6.18.58.1-microsoft-standard-WSL2` |
| WSLg | 1.0.79 |
| Distribution | Ubuntu 24.04.5 LTS (`Ubuntu-24.04`) |
| CPUs / memory | 12 vCPU / 7.6 GiB |
| Free disk in the distro | ~950 GiB on `/dev/sdd` |
| Rust | `rustc 1.99.1 (58cf8f9c3 2026-10-13)` (the `rust-toolchain.toml` pin) |
| C/C++ | GCC 13.3.0, Clang 18.1.3, LLD |
| SQLite | system `libsqlite3-dev` 3.45 (bundled SQLite also builds) |

WSL was installed without changing virtualization settings:

```powershell
wsl --install -d Ubuntu-24.04 --no-launch
```

A normal user (`ansa`, passwordless sudo) is created, and `/etc/wsl.conf`
selects it as the default:

```ini
[boot]
systemd=true
[user]
default=ansa
```

## Provisioning

```bash
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  build-essential clang lld pkg-config git curl ca-certificates \
  libssl-dev libsqlite3-dev sqlite3 \
  libx11-dev libx11-xcb-dev libxcb1-dev libxcb-render0-dev libxcb-shape0-dev \
  libxcb-xfixes0-dev libxcb-randr0-dev libxcb-xkb-dev libxcb-shm0-dev \
  libxcb-util-dev libxcb-image0-dev libxkbcommon-dev libxkbcommon-x11-dev \
  libwayland-dev libfontconfig1-dev libfreetype6-dev \
  libvulkan-dev libvulkan1 mesa-vulkan-drivers libgl1-mesa-dri vulkan-tools \
  xvfb xauth x11-utils xdotool wmctrl openbox imagemagick x11-apps xterm \
  dbus-x11 gnome-keyring libsecret-1-dev wayland-utils foot sway swaybg \
  fonts-dejavu-core fonts-noto-color-emoji python3 libdbus-1-dev rsync

curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o /tmp/rustup.sh
sh /tmp/rustup.sh -y --profile minimal --default-toolchain 1.99.1 \
  --component rustfmt --component clippy
```

No Cargo.lock, dependency version or feature was changed to make the Linux
build succeed.

## Source synchronization

The Linux checkout is a real ext4 directory (`~/ansa-linux`), not `/mnt/c`.
`scripts/wsl.ps1` mirrors the current Windows tree, including uncommitted
changes. Use `-NoSync` to rerun checks on the same mirror.

- Synchronization only accepts `/home/ansa/ansa-linux`; it checks the resolved
  path and refuses a Git checkout. Rsync stays on the source filesystem,
  ignores links outside the tree, and applies deletion within the mirror.
- The Windows and Linux `target/` directories are separate; compiled artifacts
  are never shared between operating systems.
- The mirror excludes the `.git` pointer, build output and common credential
  paths such as `.env`, SSH/GPG/cloud credential directories and private key
  files. This is a path filter, not a content scan for secrets.
- `pwsh -File scripts/wsl.ps1 sync` prints the hash of sorted regular files in
  the mirror, excluding build and dependency trees. Native scripts record the
  same hash in `target/linux-test-logs/run-*/source-state.log`.

## Workflows

Run from Windows:

```powershell
pwsh -File scripts/wsl.ps1 sync
pwsh -File scripts/wsl.ps1 build
pwsh -File scripts/wsl.ps1 workspace     # fmt + clippy + full tests
pwsh -File scripts/wsl.ps1 x11-clipboard
pwsh -File scripts/wsl.ps1 x11-window-management
pwsh -File scripts/wsl.ps1 x11-launcher
pwsh -File scripts/wsl.ps1 wayland
pwsh -File scripts/wsl.ps1 gui
pwsh -File scripts/wsl.ps1 gpui-startup
pwsh -File scripts/wsl.ps1 scripts
pwsh -File scripts/wsl.ps1 probe
pwsh -File scripts/wsl.ps1 desktop       # WSLg
pwsh -File scripts/wsl.ps1 shell
```

Run inside WSL:

```bash
./scripts/linux/probe.sh
./scripts/linux/build.sh
./scripts/linux/test-workspace.sh
./scripts/linux/test-x11-clipboard.sh
./scripts/linux/test-x11-window-management.sh
bash scripts/linux/test-x11-launcher.sh
./scripts/linux/test-wayland.sh
./scripts/linux/test-scripts.sh
./scripts/linux/test-gui.sh
bash scripts/linux/test-gpui-startup.sh
```

The X11 fixtures create their own Xvfb displays, clear
`WAYLAND_DISPLAY`/`WAYLAND_SOCKET`, and clean up their processes. The host
startup checks in `gui` and `gpui-startup` also use the current graphical
display, when available.

## What each check proves

| Check | Evidence class |
|---|---|
| `build.sh` | Linux WSL native build of the real GPUI `ansa-desktop` binary |
| `test-workspace.sh` | Linux formatting, Clippy and workspace tests |
| `test-x11-clipboard.sh` | Xvfb ICCCM/selection protocol fixtures |
| `test-x11-window-management.sh` | Xvfb + Openbox EWMH integration with independent geometry readback |
| `test-x11-launcher.sh` | Real ANSA and XTerm; synthetic XTest shortcut, native mapping, focus, geometry and close |
| `test-gui.sh` | WSLg startup smoke and isolated X11 screenshots |
| `test-gpui-startup.sh` | Two fresh launches per binary/renderer across host X11 and Xvfb; separate Vulkan and frame logs |
| `test-wayland.sh` | WSLg protocol probe and nested headless Sway fixtures where available |
| `test-scripts.sh` | Real Unix process supervision and cancellation |

## Baseline run

Source state: commit `3a69919` plus the uncommitted Phase 2 changes in the
Windows working tree. The rsync mirror (excluding `target/` and the Windows
`.git` pointer) hashed to
`9df557d2fe85a22f4b844fff51f9238490ccfad6a50d7a50988a258f61e26abf`; Windows
and Linux build directories were separate.

| Check | Result |
|---|---|
| `cargo build --locked -p ansa-desktop` | PASS, real `target/debug/ansa-desktop` |
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | PASS |
| `cargo test --workspace --locked` | 848 passed, 0 failed, 20 ignored |
| `native_x11_replay_round_trip` | PASS (text, PNG, URI, ICCCM INCR) |
| `native_x11_paste_restores_unless_replaced` | PASS (restore + newer-copy preservation) |
| X11 window-management suite (10 fixtures) | PASS under Xvfb + Openbox |
| `native_wayland_replay_round_trip` | PASS under nested headless Sway |
| Sway IPC and `wlr-foreign-toplevel` fixtures | PASS with a real `foot` client |
| `ansa-scripts` tests | 15 PASS, including SIGTERM grace and group kill |
| WSLg XWayland startup smoke | PASS (`--smoke-test`, two frames) |
| WSLg Wayland startup smoke | Incompatible: WSLg offers `xdg_wm_base` v1; GPUI requires v2 |
| GUI screenshots | 8 captured under Xvfb + Openbox (dark theme, text, icons, search, snippets, scripts, clipboard, Window Management, settings, XDG app discovery) |

Windows in the same change: 963 passed, 0 failed, 10 ignored, and workspace
Clippy passed. The Windows build was not rebuilt for the Linux-only probes;
shared-code changes were re-checked by that run.

### Screenshots

[Launcher](../alpha/screenshots/linux-wsl/01-launcher.png) ·
[Snippets](../alpha/screenshots/linux-wsl/02-snippets.png) ·
[Scripts](../alpha/screenshots/linux-wsl/03-scripts.png) ·
[Clipboard History](../alpha/screenshots/linux-wsl/04-clipboard-history.png) ·
[Window Management](../alpha/screenshots/linux-wsl/05-window-management.png) ·
[Settings result](../alpha/screenshots/linux-wsl/06-settings-result.png) ·
[Integration status](../alpha/screenshots/linux-wsl/07-settings.png) ·
[XDG app discovery](../alpha/screenshots/linux-wsl/08-linux-app-discovery.png)

### Defects and fixes found by the native runs

1. `Launcher.visible` was compiled only on Windows/macOS but read by the
   shared clipboard-copy flow; the Linux build failed with `E0609`. The field
   was made unconditional in the baseline. The X11 launcher now reads back
   mapping changes and can hide and reopen its retained window.
2. Linux-only Clippy `filter_map_bool_then` in the saved-layout catalog was
   fixed with `filter().map()`.
3. `WAYLAND_SOCKET`/`WAYLAND_DISPLAY` exported but empty selected the Wayland
   backend and disabled X11. Both the window and clipboard probes now require a
   non-empty value.
4. The X11 fixture itself had malformed `WM_NORMAL_HINTS` and read
   `_NET_SUPPORTED`/`_NET_WM_STATE`/`_NET_ACTIVE_WINDOW` with the wrong property
   types; after correcting the fixture, ANSA correctly denies placement that the
   window manager disallows for a fixed-size window.
5. Restoration of ANSA's own earlier replay keeps the replay marker by design,
   so a capture reads it as payload-free. The insertion fixture now seeds an
   ordinary external selection (a plain-text owner in the test client) and
   verifies both the inserted content and the restored text.

## X11 launcher and WSLg follow-up

- WSLg's Weston exposes no `ext-data-control-v1`/`zwlr-data-control-v1` and no
  foreign-toplevel manager, so ANSA's Wayland clipboard history and window
  management cannot run there.
- `x11-launcher` passed in `run-hvtmdVGi`, source SHA-256
  `c5ed45d6941b6668b47ef71e02a62777381319151e061c36683585b881c426bc`.
  XTest delivered Ctrl+Space both ways, root Escape minimized the launcher and
  restored target focus, the same XID was reused, and XTerm moved to
  `(2, 21, 634, 771)` on a 1280×800 screen. WM close exited cleanly. The run
  exposed GPUI 0.2.2 panics in its X11 raw handle and redundant quit from
  `WM_DELETE_WINDOW`; ANSA avoids both paths.
- The initial comparison (`run-T03eOW2d`, source SHA-256
  `9ebf451709a9e9f0621caae8da4008fb1b7dc54566fbbbc2605d9f77554737e3`)
  ran without a VM restart. Bare GPUI passed twice on WSLg under both driver
  selections. ANSA timed out before the first callback in all four WSLg
  attempts, after window creation. The default Vulkan loader chose llvmpipe on
  this host as well. Under Xvfb/lavapipe ANSA passed twice while the default
  bare probe stalled twice. These results do not establish a GPU cleanup
  failure or a one-launch-per-boot restriction. Root cause remains open.
- A second comparison (`run-ZRp1J5nz`, source SHA-256
  `c9ade4fb3234fbcb4b99a9fd1fdd7c889bd104d3bb6e17164b383eb778f904c5`)
  used both the bare probe's default window and its launcher-sized frameless
  window. On WSLg both probe variants passed twice per driver selection while
  all four ANSA runs still timed out after creating a window. Xvfb reversed
  the outcome: both ANSA runs passed and the four bare-probe runs timed out.
  No WSL shutdown was performed.
- `run-tzs8fXaT` (SHA-256
  `ead09172ed64051f86d6b1b5cdd1bc068d12d05e2a0567703a030d115378aa29`)
  also tried setting a title after window creation. All 12 bare-GPUI WSLg
  launches passed; all four ANSA WSLg launches timed out. As before, ANSA
  passed twice on Xvfb while the bare probes timed out. The title update on
  its own did not reproduce the WSLg stall.
- A fresh `gui` run always checks its current binary. The Wayland protocol
  preflight distinguishes incompatibility from a startup failure. GPUI binds
  `wl_compositor` **3–6** and `xdg_wm_base` **2–5**; the WSLg compositor's v4
  `wl_compositor` is inside the range. WSLg's v1 `xdg_wm_base` is below it.
- Try `env -u WAYLAND_DISPLAY -u WAYLAND_SOCKET XDG_SESSION_TYPE=wayland
  ./target/debug/ansa-desktop` to select XWayland rendering on a desktop with
  the default Wayland socket. Session-based window and clipboard capabilities
  still depend on the actual Wayland protocols. Screenshots are taken under
  isolated Xvfb + Openbox.

### Regression evidence

| Gate | Result and run |
|---|---|
| Linux desktop build | Passed, `run-LQi3kYTL` |
| Linux full workspace | Formatting and Clippy passed; 848 passed, 0 failed, 21 ignored, `run-BRh4dnZG` |
| X11 launcher and EWMH | Lifecycle including nested Settings Escape and target minimization passed (`run-vCUOJweb`); 11 Openbox fixtures passed, including shortcut delivery, conflict detection, rebinding after a real keymap change and grab release (`run-fSsxoytZ`) |
| Linux clipboard | Both X11 fixtures passed, `run-2rNslqi7` |
| Unix scripts | 15 passed, `run-4vEX2XVX` |
| Windows workspace and desktop | 963 passed, 0 failed, 10 ignored; Clippy with denied warnings and desktop build passed |
| Nested Wayland | Rich clipboard, Sway IPC list/focus, foreign-toplevel list/focus/close and native GPUI desktop startup passed, `run-gMCZv3Wg` |
| Host GUI | WSLg XWayland startup timed out before the first frame; the WSLg Wayland preflight rejected `xdg_wm_base` v1 before GPUI initialized (`run-SyKgC3kV`) |
| X11 screenshots | Launcher, Snippets, Scripts and Clipboard History were captured in `run-SyKgC3kV`; later images repeated the launcher view. Those files do not verify Window Management, Settings or app discovery in this run. |

The build, X11 clipboard and scripts runs above tested mirror SHA-256
`696b9e7fc6f71db7339acac4151cbcf974e46125df50c2c462e84c9865c0200b`;
the nested Wayland run shares the hash of `run-ZRp1J5nz`. The latest full
workspace, launcher and EWMH fixtures tested SHA-256
`fad2ac96d099b686a1e4188afa45aa377846cfdf85711bbf5fdacd9d26709f2f`.
The latest GUI run tested SHA-256
`095a4a921560900b9de766aabb7a000d433b23399e962774da1af9ec85fa46e5`.
The test artifacts are below `/home/ansa/ansa-linux/target/linux-test-logs`.

Of the 21 workspace ignores, 16 are isolated native fixtures: ten Openbox/Xvfb
window-management cases, one X11 shortcut case, two X11 clipboard cases, and the three nested Sway
clipboard/window cases. The remaining five are `real_clipboard_poll_and_search_probe`
(reads the real session clipboard), `native_desktop_capture_probe` (requires a
prepared desktop clipboard), `native_keyring_round_trip_and_backup` (requires an
unlocked persistent keyring), `no_keyring_profile_never_silently_downgrades`
(requires an isolated session without Secret Service), and the ignored
`text_input` usage example (illustrative GPUI application context).

The Windows workspace ignores the two interactive window-management
fixtures (temporary windows and Notepad/Calculator), the live window/monitor
enumeration fixture, a Snipping Tool installation probe, five live clipboard
diagnostics (read, snapshot, watcher, poll/search, and write), and the
illustrative `text_input` doctest. Those diagnostics need controlled desktop
state or user-installed components. No macOS runner was used for this revision.

### X11 workspace follow-up

`run-jihDSE85`, `run-aL0hRIwd`, and the workspace gate `run-s15b9mTo`
tested source SHA-256
`83adfd0e423c1db68531d4a00f1c685f26397e73abf17cb7938d3c31a55ab890`.
The Openbox fixture set UTF-8 desktop names, checked current workspace and
wraparound in both directions, and read back both window and desktop
properties independently. Out-of-range destinations were rejected.

The desktop fixture used synthetic keys through root search and the
Switch Windows action menu. It verified moves leave the current desktop
unchanged, a switch dismisses ANSA, and Ctrl+Space reuses the same launcher
on the new desktop. The first GUI run exposed that a workspace picker
opened from root search did not render its focused input; the launcher
now renders that menu on the root screen too.

Two further fixture findings were fixed rather than glossed over:

- “Window Management Settings” was captured by the shared `window` search
  prefix and opened an empty window browser, and the Unix catalog never
  published or linked that settings surface. It is now an executable root
  command and a contextual action on macOS/X11.
- Under Xvfb with software Vulkan, remapping the minimized launcher can stall
  the UI for about 4.7 s before the first frame. A user-initiated summon is
  now accepted within a bounded 6 s instead of being dropped; this remains
  virtual-rendering evidence, not a physical-desktop latency result.

## Limits

- WSLg is a fixed Weston-based compositor. Missing data-control or
  foreign-toplevel globals there are a WSLg restriction, not a general Linux
  restriction.
- Nested Sway runs on a headless backend; it does not prove a physical
  multi-output desktop, GPU rendering, or compositor shortcut policy.
- Physical mixed-DPI, multi-monitor, hardware hotkey and compositor-specific
  acceptance remain open; see the platform matrix in
  [platform-parity.md](../platform-parity.md).
