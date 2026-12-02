use std::time::Instant;

use ansa_clipboard::{ClipboardContent, X11PasteSelection};
use x11rb::connection::Connection;
use x11rb::protocol::xkb::{ConnectionExt as _, Group, ID};
use x11rb::protocol::xproto::{ConnectionExt as _, KEY_PRESS_EVENT, KEY_RELEASE_EVENT};
use x11rb::protocol::xtest::ConnectionExt as _;

use super::{
    capture_managed, focus, placement_context, read_active_window, Context, X11PlacementTarget,
    X11_TIMEOUT,
};
use crate::window::{WindowError, WindowOutcome};

fn request_error<E: std::fmt::Display>(reason: &'static str) -> impl FnOnce(E) -> WindowError {
    move |error| super::platform_error(reason, error)
}

/// Dispatch a paste chord only while the checked target owns core keyboard
/// focus and the new selection is still owned by ANSA. XTest cannot report
/// whether an app inserted the text.
pub fn paste_x11_snippet(
    target: &X11PlacementTarget,
    content: &ClipboardContent,
) -> Result<WindowOutcome, WindowError> {
    if !matches!(content, ClipboardContent::Text(_)) {
        return Err(WindowError::Invalid {
            reason: "checked snippet paste requires text".into(),
        });
    }
    let context = placement_context()?;
    let conn = &context.conn;
    let id = target.id;
    if capture_managed(&context, id)?.as_ref() != Some(target) {
        return Err(WindowError::NotFound { id: id.into() });
    }
    if conn
        .xtest_get_version(2, 2)
        .ok()
        .and_then(|query| query.reply().ok())
        .is_none()
        || !conn
            .xkb_use_extension(1, 0)
            .ok()
            .and_then(|query| query.reply().ok())
            .is_some_and(|reply| reply.supported)
    {
        return Ok(WindowOutcome::Unsupported {
            reason: "XTest or XKB is unavailable; use Copy Snippet".into(),
        });
    }
    let clipboard = conn
        .intern_atom(false, b"CLIPBOARD")
        .map_err(request_error("look up clipboard atom"))?
        .reply()
        .map_err(request_error("look up clipboard atom"))?
        .atom;
    if focus(&context, id, id.into())? != WindowOutcome::Applied {
        return Ok(WindowOutcome::Denied {
            reason: "could not focus the original window; use Copy Snippet".into(),
        });
    }
    let selection = ansa_clipboard::write_x11_clipboard_for_paste(content, id)
        .map_err(request_error("copy snippet"))?;
    conn.stream().set_deadline(Instant::now() + X11_TIMEOUT);
    // Set up/act on one connection. Disconnect is also a server-grab release
    // path if the socket fails or the deadline expires.
    conn.grab_server()
        .map_err(request_error("fence paste"))?
        .check()
        .map_err(request_error("fence paste"))?;
    let result = dispatch(&context, target, clipboard, &selection);
    conn.ungrab_server()
        .map_err(request_error("release paste fence"))?
        .check()
        .map_err(request_error("release paste fence"))?;
    result
}

fn dispatch(
    context: &Context,
    target: &X11PlacementTarget,
    clipboard: u32,
    selection: &X11PasteSelection,
) -> Result<WindowOutcome, WindowError> {
    let conn = &context.conn;
    if conn
        .get_selection_owner(clipboard)
        .map_err(request_error("query clipboard owner"))?
        .reply()
        .map_err(request_error("query clipboard owner"))?
        .owner
        != selection.owner()
    {
        return Ok(WindowOutcome::Denied {
            reason: "clipboard conflict; the newer content was preserved".into(),
        });
    }
    if capture_managed(context, target.id)?.as_ref() != Some(target)
        || read_active_window(context) != Some(target.id)
        || !owns_focus(context, target.id)?
    {
        return Ok(WindowOutcome::Denied {
            reason: "target lost keyboard focus; snippet copied for manual paste".into(),
        });
    }
    let keyboard = conn
        .xkb_get_state(ID::USE_CORE_KBD.into())
        .map_err(request_error("query keyboard state"))?
        .reply()
        .map_err(request_error("query keyboard state"))?;
    if keyboard.group != Group::M1 || u16::from(keyboard.base_mods | keyboard.latched_mods) != 0 {
        return Ok(WindowOutcome::Denied {
            reason: "a modifier is active or the keyboard group is unsupported; snippet copied"
                .into(),
        });
    }
    let setup = conn.setup();
    let first = setup.min_keycode;
    let count = setup
        .max_keycode
        .checked_sub(first)
        .and_then(|count| count.checked_add(1))
        .ok_or(WindowError::Unsupported {
            reason: "invalid X11 keycode range".into(),
        })?;
    let mapping = conn
        .get_keyboard_mapping(first, count)
        .map_err(request_error("query keyboard mapping"))?
        .reply()
        .map_err(request_error("query keyboard mapping"))?;
    let stride = usize::from(mapping.keysyms_per_keycode);
    let code = |symbol| {
        (stride > 0)
            .then(|| {
                mapping
                    .keysyms
                    .chunks_exact(stride)
                    .position(|group| group[0] == symbol)
                    .and_then(|index| u8::try_from(index).ok())
                    .and_then(|index| first.checked_add(index))
            })
            .flatten()
            .ok_or(WindowError::Unsupported {
                reason: "paste keys are not mapped; snippet copied".into(),
            })
    };
    let shifted = [
        "gnome-terminal",
        "org.gnome.terminal",
        "konsole",
        "xfce4-terminal",
        "kitty",
        "alacritty",
    ]
    .iter()
    .any(|class| target.class.eq_ignore_ascii_case(class));
    let control = code(0xffe3)?; // XK_Control_L
    let shift = shifted.then(|| code(0xffe1)).transpose()?; // XK_Shift_L
    let letter = code(u32::from(b'v'))?;
    let modifiers = conn
        .get_modifier_mapping()
        .map_err(request_error("query modifier mapping"))?
        .reply()
        .map_err(request_error("query modifier mapping"))?;
    let stride = modifiers.keycodes.len() / 8;
    let mask = |key| {
        modifiers
            .keycodes
            .chunks(stride.max(1))
            .enumerate()
            .fold(0u16, |mask, (index, group)| {
                if group.contains(&key) {
                    mask | (1 << index)
                } else {
                    mask
                }
            })
    };
    let lock_mask = [0xffe5, 0xff7f] // Caps Lock and Num Lock
        .into_iter()
        .filter_map(|key| code(key).ok())
        .map(mask)
        .fold(0, |left, right| left | right)
        & !0b101;
    if mask(control) != 0b100
        || shift.is_some_and(|key| mask(key) != 0b001)
        || mask(letter) != 0
        || u16::from(keyboard.locked_mods) & !lock_mask != 0
    {
        return Ok(WindowOutcome::Denied {
            reason: "the active modifier map does not support checked paste; snippet copied".into(),
        });
    }
    let mut chord = vec![control];
    chord.extend(shift);
    chord.push(letter);
    let pressed = conn
        .query_keymap()
        .map_err(request_error("query pressed keys"))?
        .reply()
        .map_err(request_error("query pressed keys"))?;
    if chord
        .iter()
        .any(|key| pressed.keys[usize::from(*key) / 8] & (1 << (key % 8)) != 0)
    {
        return Ok(WindowOutcome::Denied {
            reason: "a paste key is already held down; snippet copied".into(),
        });
    }
    let send = |kind, key| -> Result<(), WindowError> {
        conn.xtest_fake_input(kind, key, 0, 0, 0, 0, 0)
            .map_err(request_error("dispatch XTest input"))?
            .check()
            .map_err(request_error("dispatch XTest input"))
    };
    let mut pressed = Vec::new();
    let mut result = Ok(());
    for key in chord {
        if let Err(error) = send(KEY_PRESS_EVENT, key) {
            result = Err(error);
            break;
        }
        pressed.push(key);
    }
    for key in pressed.into_iter().rev() {
        if let Err(error) = send(KEY_RELEASE_EVENT, key) {
            result = Err(error);
        }
    }
    result?;
    selection.mark_dispatched();
    Ok(WindowOutcome::Unverified {
        reason: "paste shortcut dispatched; insertion was not verified".into(),
    })
}

fn owns_focus(context: &Context, target: u32) -> Result<bool, WindowError> {
    let conn = &context.conn;
    let mut window = conn
        .get_input_focus()
        .map_err(request_error("query core focus"))?
        .reply()
        .map_err(request_error("query core focus"))?
        .focus;
    for _ in 0..32 {
        if window == target {
            return Ok(true);
        }
        if window <= 1 || window == context.root {
            break;
        }
        window = conn
            .query_tree(window)
            .map_err(request_error("query focus ancestry"))?
            .reply()
            .map_err(request_error("query focus ancestry"))?
            .parent;
    }
    Ok(false)
}
