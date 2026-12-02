//! Pure EWMH property parsing and display-selection math.
//!
//! This module deliberately has no X11 dependency, so it compiles and is
//! unit-tested on every host (including this Windows CI host). The X11 native
//! module supplies property bytes and calls these functions.

use super::WindowBounds;
use super::{sanitize_text, MAX_WINDOW_APP_CHARS, MAX_WINDOW_TITLE_CHARS};

#[derive(Default)]
pub(crate) struct FrameExtents {
    left: u32,
    right: u32,
    top: u32,
    bottom: u32,
}

impl FrameExtents {
    pub(crate) fn from_values(values: &[u32]) -> Option<Self> {
        let &[left, right, top, bottom] = values else {
            return None;
        };
        if values.iter().any(|&extent| extent > 4096) {
            return None;
        }
        Some(Self {
            left,
            right,
            top,
            bottom,
        })
    }

    pub(crate) fn outer_from_client(&self, bounds: WindowBounds) -> WindowBounds {
        WindowBounds::new(
            bounds.x.saturating_sub(self.left as i32),
            bounds.y.saturating_sub(self.top as i32),
            bounds.width.saturating_add(self.left + self.right),
            bounds.height.saturating_add(self.top + self.bottom),
        )
    }

    pub(crate) fn client_from_outer(&self, bounds: WindowBounds) -> Option<WindowBounds> {
        let width = bounds.width.checked_sub(self.left + self.right)?;
        let height = bounds.height.checked_sub(self.top + self.bottom)?;
        if width == 0 || height == 0 {
            return None;
        }
        Some(WindowBounds::new(
            bounds.x.checked_add(self.left as i32)?,
            bounds.y.checked_add(self.top as i32)?,
            width,
            height,
        ))
    }
}

#[cfg(test)]
#[test]
fn frame_extents_round_trip_negative_monitor_coordinates() {
    let frame = FrameExtents::from_values(&[4, 6, 28, 5]).unwrap();
    let outer = WindowBounds::new(-1440, -240, 720, 800);
    let client = frame.client_from_outer(outer).unwrap();
    assert_eq!(client, WindowBounds::new(-1436, -212, 710, 767));
    assert_eq!(frame.outer_from_client(client), outer);
    assert!(frame
        .client_from_outer(WindowBounds::new(0, 0, 10, 33))
        .is_none());
    assert!(FrameExtents::from_values(&[0, 4097, 2, 3]).is_none());
}

/// Observed `_NET_WM_STATE` summary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum X11State {
    Normal,
    Minimized,
    Maximized,
    Fullscreen,
}

/// Parses a property whose format is 32 bits per item.
pub(crate) fn parse_u32_array(bytes: &[u8]) -> Vec<u32> {
    bytes
        .chunks(4)
        .filter_map(|chunk| match chunk {
            [a, b, c, d] => Some(u32::from_ne_bytes([*a, *b, *c, *d])),
            _ => None,
        })
        .collect()
}

/// Returns whether a 32-bit property contains `value`.
#[cfg(test)]
pub(crate) fn contains_u32(bytes: &[u8], value: u32) -> bool {
    parse_u32_array(bytes).contains(&value)
}

/// Decodes a bounded `_NET_WM_NAME`/`WM_NAME` value.
pub(crate) fn parse_title(bytes: &[u8]) -> String {
    sanitize_text(
        &String::from_utf8_lossy(bytes).replace('\0', ""),
        MAX_WINDOW_TITLE_CHARS,
    )
}

/// Decodes a bounded `WM_CLASS` value.
///
/// `WM_CLASS` contains two NUL-separated strings: the instance name and the
/// class name. The class name is the better user-facing label, so it is
/// preferred when present.
pub(crate) fn parse_wm_class(bytes: &[u8]) -> String {
    let mut parts = bytes
        .split(|byte| *byte == 0)
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .filter(|part| !part.is_empty());
    let instance = parts.next().unwrap_or_default();
    let class = parts.next().unwrap_or_default();
    let label = if class.is_empty() { instance } else { class };
    sanitize_text(&label, MAX_WINDOW_APP_CHARS)
}

/// Summarizes `_NET_WM_STATE` atoms.
///
/// Fullscreen takes precedence over hidden and maximized. A maximized state
/// requires both the vertical and horizontal atoms, matching the EWMH
/// definition; a single atom is not reported as maximized.
pub(crate) fn state_from_atoms(
    atoms: &[u32],
    hidden: u32,
    maximized_vert: u32,
    maximized_horz: u32,
    fullscreen: u32,
) -> X11State {
    if fullscreen != 0 && atoms.contains(&fullscreen) {
        X11State::Fullscreen
    } else if hidden != 0 && atoms.contains(&hidden) {
        X11State::Minimized
    } else if maximized_vert != 0
        && maximized_horz != 0
        && atoms.contains(&maximized_vert)
        && atoms.contains(&maximized_horz)
    {
        X11State::Maximized
    } else {
        X11State::Normal
    }
}

/// Selects the `_NET_WORKAREA` rectangle for `desktop`.
///
/// The property is an array of four CARDINAL values per desktop in the order
/// `(x, y, width, height)`. Negative virtual-screen origins are encoded as
/// two's-complement `u32` values and are converted back to `i32`.
pub(crate) fn work_area(values: &[u32], desktop: u32) -> Option<(i32, i32, u32, u32)> {
    let start = (desktop as usize).checked_mul(4)?;
    let area = values.get(start..start + 4)?;
    let width = area[2];
    let height = area[3];
    if width == 0 || height == 0 {
        return None;
    }
    Some((area[0] as i32, area[1] as i32, width, height))
}

/// Returns the display with the largest overlap with `bounds`.
///
/// Ties prefer the lower display index. A window that does not overlap any
/// display returns `None` rather than a fabricated index.
pub(crate) fn display_for_bounds(
    bounds: (i32, i32, u32, u32),
    displays: &[(i32, i32, u32, u32)],
) -> Option<usize> {
    let mut best = None;
    for (index, &display) in displays.iter().enumerate() {
        let area = intersection_area(bounds, display);
        if area == 0 {
            continue;
        }
        match best {
            Some((_, best_area)) if best_area >= area => {}
            _ => best = Some((index, area)),
        }
    }
    best.map(|(index, _)| index)
}

fn intersection_area(a: (i32, i32, u32, u32), b: (i32, i32, u32, u32)) -> u64 {
    let left = i64::from(a.0).max(i64::from(b.0));
    let top = i64::from(a.1).max(i64::from(b.1));
    let right = (i64::from(a.0) + i64::from(a.2)).min(i64::from(b.0) + i64::from(b.2));
    let bottom = (i64::from(a.1) + i64::from(a.3)).min(i64::from(b.1) + i64::from(b.3));
    if right <= left || bottom <= top {
        0
    } else {
        ((right - left) as u64).saturating_mul((bottom - top) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn atoms(values: &[u32]) -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_ne_bytes())
            .collect()
    }

    #[test]
    fn parses_32_bit_properties_with_a_bounded_trailing_chunk() {
        let mut bytes = atoms(&[1, 2, u32::MAX]);
        bytes.push(0xff);
        assert_eq!(parse_u32_array(&bytes), vec![1, 2, u32::MAX]);
        assert!(parse_u32_array(&[]).is_empty());
        assert!(contains_u32(&bytes, 2));
        assert!(!contains_u32(&bytes, 3));
    }

    #[test]
    fn decodes_utf8_titles_and_removes_control_characters() {
        assert_eq!(parse_title(b"hello\0"), "hello");
        assert_eq!(parse_title("caf\u{e9}".as_bytes()), "caf\u{e9}");
        assert_eq!(parse_title(b"a\tb\nc"), "a b c");
        assert_eq!(parse_title(&[0xff, 0xfe]), "\u{fffd}\u{fffd}");
        assert_eq!(parse_title(&[b'x'; 600]).chars().count(), 512);
    }

    #[test]
    fn wm_class_prefers_the_class_name_and_falls_back() {
        assert_eq!(parse_wm_class(b"instance\0Class\0"), "Class");
        assert_eq!(parse_wm_class(b"instance\0\0"), "instance");
        assert_eq!(parse_wm_class(b""), "");
    }

    #[test]
    fn state_atoms_use_ewmh_precedence() {
        let hidden = 1;
        let vert = 2;
        let horz = 3;
        let full = 4;
        assert_eq!(
            state_from_atoms(&[full, hidden, vert, horz], hidden, vert, horz, full),
            X11State::Fullscreen
        );
        assert_eq!(
            state_from_atoms(&[hidden, vert, horz], hidden, vert, horz, full),
            X11State::Minimized
        );
        assert_eq!(
            state_from_atoms(&[vert, horz], hidden, vert, horz, full),
            X11State::Maximized
        );
        assert_eq!(
            state_from_atoms(&[vert], hidden, vert, horz, full),
            X11State::Normal
        );
        assert_eq!(
            state_from_atoms(&[], hidden, vert, horz, full),
            X11State::Normal
        );
    }

    #[test]
    fn work_area_selects_the_current_desktop_and_rejects_empty_rectangles() {
        let values = [(-1920i32) as u32, 0, 1920, 1080, 0, 0, 2560, 1440];
        assert_eq!(work_area(&values, 0), Some((-1920, 0, 1920, 1080)));
        assert_eq!(work_area(&values, 1), Some((0, 0, 2560, 1440)));
        assert_eq!(work_area(&values, 2), None);
        assert_eq!(work_area(&[0, 0, 0, 100], 0), None);
        assert_eq!(work_area(&[], 0), None);
    }

    #[test]
    fn display_selection_uses_largest_overlap_and_a_stable_tie_break() {
        let displays = [
            (0, 0, 1920, 1080),
            (1920, 0, 1920, 1080),
            (-1920, 0, 1920, 1080),
        ];
        assert_eq!(display_for_bounds((100, 100, 300, 300), &displays), Some(0));
        assert_eq!(
            display_for_bounds((1900, 100, 300, 300), &displays),
            Some(1)
        );
        assert_eq!(
            display_for_bounds((-500, 100, 300, 300), &displays),
            Some(2)
        );
        assert_eq!(display_for_bounds((9000, 9000, 10, 10), &displays), None);
        // Equal overlap with displays 0 and 1: the lower index wins.
        let split = [(0, 0, 100, 100), (100, 0, 100, 100)];
        assert_eq!(display_for_bounds((50, 10, 100, 10), &split), Some(0));
    }
}
