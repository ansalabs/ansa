//! Data-driven window commands and work-area geometry.

use super::{WindowBounds, WorkArea};

/// Rectangle edges in 120ths of a work area. Halves, thirds and fourths are exact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    edges: [u8; 4],
}

impl Region {
    pub const FULL: Self = Self::new(0, 0, 120, 120);

    const fn new(left: u8, top: u8, right: u8, bottom: u8) -> Self {
        assert!(left < right && top < bottom && right <= 120 && bottom <= 120);
        Self {
            edges: [left, top, right, bottom],
        }
    }

    pub fn from_edges(edges: [u8; 4]) -> Option<Self> {
        let [left, top, right, bottom] = edges;
        (left < right && top < bottom && right <= 120 && bottom <= 120).then_some(Self { edges })
    }

    pub fn normalized(self) -> [f32; 4] {
        let [left, top, right, bottom] = self.edges;
        [left, top, right - left, bottom - top].map(|value| f32::from(value) / 120.)
    }

    pub fn edges(self) -> [u8; 4] {
        self.edges
    }

    pub fn capture(bounds: WindowBounds, work: WorkArea) -> Self {
        let x = |pixel: i32| relative_edge(pixel, work.x, work.width);
        let y = |pixel: i32| relative_edge(pixel, work.y, work.height);
        let left = x(bounds.x).min(119);
        let top = y(bounds.y).min(119);
        Self::new(
            left,
            top,
            x(bounds.right()).max(left + 1),
            y(bounds.bottom()).max(top + 1),
        )
    }

    pub fn bounds(self, work: WorkArea, gaps: Gaps) -> WindowBounds {
        let [left, top, right, bottom] = self.edges;
        let (x, width) = axis(
            work.width,
            left,
            right,
            gaps.horizontal,
            gaps.edge_horizontal,
        );
        let (y, height) = axis(work.height, top, bottom, gaps.vertical, gaps.edge_vertical);
        WindowBounds::new(work.x + x, work.y + y, width, height)
    }
}

fn relative_edge(pixel: i32, origin: i32, span: u32) -> u8 {
    let span = i64::from(span);
    let offset = (i64::from(pixel) - i64::from(origin)).clamp(0, span);
    ((offset * 120 + span / 2) / span) as u8
}

fn axis(span: u32, start: u8, end: u8, gap: u16, edge: u16) -> (i32, u32) {
    let edge = u32::from(edge).min((span - 1) / 2);
    let inner = u64::from(span - 2 * edge);
    let boundary = |part| edge + (inner * u64::from(part) / 120) as u32;
    let from = boundary(start);
    let to = boundary(end);
    let leading = if start == 0 { 0 } else { u32::from(gap) / 2 };
    let trailing = if end == 120 {
        0
    } else {
        u32::from(gap).div_ceil(2)
    };
    let left = (from + leading).min(to.saturating_sub(1)).min(span - 1);
    (
        left as i32,
        to.saturating_sub(trailing).saturating_sub(left).max(1),
    )
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Gaps {
    pub horizontal: u16,
    pub vertical: u16,
    pub edge_horizontal: u16,
    pub edge_vertical: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Anchor {
    Start,
    Center,
    End,
    Keep,
}

pub fn alignment(label: &str) -> Option<[Anchor; 2]> {
    Some(
        match label.trim().to_ascii_lowercase().replace('-', " ").as_str() {
            "" | "top left" => [Start, Start],
            "top center" => [Center, Start],
            "top right" => [End, Start],
            "center left" => [Start, Center],
            "center" => [Center, Center],
            "center right" => [End, Center],
            "bottom left" => [Start, End],
            "bottom center" => [Center, End],
            "bottom right" => [End, End],
            _ => return None,
        },
    )
}

impl Anchor {
    pub fn fraction(self) -> f64 {
        match self {
            Start | Keep => 0.,
            Center => 0.5,
            End => 1.,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresetGeometry {
    Region(Region),
    Pixels { rect: [i32; 4], anchor: [Anchor; 2] },
}

impl PresetGeometry {
    pub fn bounds(self, work: WorkArea, gaps: Gaps) -> WindowBounds {
        match self {
            Self::Region(region) => region.bounds(work, gaps),
            Self::Pixels {
                rect: [x, y, w, h],
                anchor: [horizontal, vertical],
            } => {
                let inner = WorkArea::from_bounds(Region::FULL.bounds(work, gaps));
                let width = (w.max(1) as u32).min(inner.width);
                let height = (h.max(1) as u32).min(inner.height);
                let x = inner
                    .x
                    .saturating_add(
                        (f64::from(inner.width - width) * horizontal.fraction()).round() as i32,
                    )
                    .saturating_add(x);
                let y = inner
                    .y
                    .saturating_add(
                        (f64::from(inner.height - height) * vertical.fraction()).round() as i32,
                    )
                    .saturating_add(y);
                WindowBounds::new(x, y, width, height).clamped_to(inner)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Tile(Region),
    TileOnDisplay {
        region: Region,
        work: WorkArea,
        maximize: bool,
    },
    Preset {
        geometry: PresetGeometry,
        display: Option<WorkArea>,
        use_gaps: bool,
    },
    Resize {
        width: u32,
        height: u32,
    },
    Position {
        x: i32,
        y: i32,
    },
    Move(Anchor, Anchor),
    Grow(i32),
    MaxWidth,
    MaxHeight,
    Maximize,
    Minimize,
    MinimizeDisplay,
    Restore,
    Undo,
    ToggleMaximize,
    ToggleTopmost,
    Close,
    DisplayStep(i32),
    Display(WorkArea),
    Focus,
    FocusStep {
        step: i32,
        same_app: bool,
    },
}

impl Operation {
    pub fn preview(self) -> Option<Region> {
        Some(match self {
            Self::Tile(region) | Self::TileOnDisplay { region, .. } => region,
            Self::Preset {
                geometry, display, ..
            } => {
                let work = display.unwrap_or(WorkArea::new(0, 0, 1920, 1080));
                Region::capture(geometry.bounds(work, Gaps::default()), work)
            }
            Self::Maximize => Region::FULL,
            Self::MaxWidth => Region::new(0, 24, 120, 96),
            Self::MaxHeight => Region::new(24, 0, 96, 120),
            Self::Move(horizontal, vertical) => {
                let start = |anchor| match anchor {
                    Anchor::Start => 0,
                    Anchor::Keep | Anchor::Center => 24,
                    Anchor::End => 48,
                };
                let (x, y) = (start(horizontal), start(vertical));
                Region::new(x, y, x + 72, y + 72)
            }
            _ => return None,
        })
    }

    pub fn primary(self) -> &'static str {
        match self {
            Self::Tile(_) | Self::TileOnDisplay { .. } | Self::Preset { .. } => "Apply Layout",
            Self::Move(..) | Self::Display(_) | Self::DisplayStep(_) | Self::Position { .. } => {
                "Move Window"
            }
            Self::Grow(_) | Self::MaxWidth | Self::MaxHeight | Self::Resize { .. } => {
                "Resize Window"
            }
            Self::Focus | Self::FocusStep { .. } => "Focus Window",
            Self::Maximize => "Maximize Window",
            Self::Minimize => "Minimize Window",
            Self::MinimizeDisplay => "Minimize Windows",
            Self::Restore | Self::Undo => "Restore Window",
            Self::ToggleMaximize => "Toggle Maximize",
            Self::ToggleTopmost => "Toggle Always on Top",
            Self::Close => "Close Window",
        }
    }
}

#[derive(Debug)]
pub struct Definition {
    pub id: &'static str,
    pub title: &'static str,
    pub family: &'static str,
    pub alias: &'static str,
    pub operation: Operation,
}

macro_rules! catalog {
    ($($family:literal { $($id:literal, $title:literal, $alias:literal => $operation:expr;)+ })+) => {
        pub static COMMANDS: &[Definition] = &[
            $($(Definition { id: $id, title: $title, family: $family, alias: $alias, operation: $operation },)+)+
        ];
    };
}

const fn tile(l: u8, t: u8, r: u8, b: u8) -> Operation {
    Operation::Tile(Region::new(l, t, r, b))
}

use Anchor::{Center, End, Keep, Start};
use Operation::*;

catalog! {
    "Halves" {
        "left-half", "Left Half", "snap left" => tile(0, 0, 60, 120);
        "right-half", "Right Half", "snap right" => tile(60, 0, 120, 120);
        "top-half", "Top Half", "snap top" => tile(0, 0, 120, 60);
        "bottom-half", "Bottom Half", "snap bottom" => tile(0, 60, 120, 120);
    }
    "Thirds" {
        "first-third", "First Third", "left third" => tile(0, 0, 40, 120);
        "center-third", "Center Third", "middle column" => tile(40, 0, 80, 120);
        "last-third", "Last Third", "right third" => tile(80, 0, 120, 120);
        "first-two-thirds", "First Two Thirds", "left two thirds" => tile(0, 0, 80, 120);
        "last-two-thirds", "Last Two Thirds", "right two thirds" => tile(40, 0, 120, 120);
        "top-third", "Top Third", "upper third" => tile(0, 0, 120, 40);
        "middle-third", "Middle Third", "middle row" => tile(0, 40, 120, 80);
        "bottom-third", "Bottom Third", "lower third" => tile(0, 80, 120, 120);
        "top-two-thirds", "Top Two Thirds", "upper two thirds" => tile(0, 0, 120, 80);
        "bottom-two-thirds", "Bottom Two Thirds", "lower two thirds" => tile(0, 40, 120, 120);
    }
    "Quarters" {
        "top-left-quarter", "Top Left Quarter", "upper left quadrant" => tile(0, 0, 60, 60);
        "top-right-quarter", "Top Right Quarter", "upper right quadrant" => tile(60, 0, 120, 60);
        "bottom-left-quarter", "Bottom Left Quarter", "lower left quadrant" => tile(0, 60, 60, 120);
        "bottom-right-quarter", "Bottom Right Quarter", "lower right quadrant" => tile(60, 60, 120, 120);
    }
    "Fourths" {
        "first-fourth", "First Fourth", "left fourth" => tile(0, 0, 30, 120);
        "second-fourth", "Second Fourth", "second column" => tile(30, 0, 60, 120);
        "third-fourth", "Third Fourth", "third column" => tile(60, 0, 90, 120);
        "last-fourth", "Last Fourth", "right fourth" => tile(90, 0, 120, 120);
    }
    "Sixths" {
        "top-left-sixth", "Top Left Sixth", "upper left sixth" => tile(0, 0, 40, 60);
        "top-center-sixth", "Top Center Sixth", "upper middle sixth" => tile(40, 0, 80, 60);
        "top-right-sixth", "Top Right Sixth", "upper right sixth" => tile(80, 0, 120, 60);
        "bottom-left-sixth", "Bottom Left Sixth", "lower left sixth" => tile(0, 60, 40, 120);
        "bottom-center-sixth", "Bottom Center Sixth", "lower middle sixth" => tile(40, 60, 80, 120);
        "bottom-right-sixth", "Bottom Right Sixth", "lower right sixth" => tile(80, 60, 120, 120);
    }
    "Size and Position" {
        "maximize", "Maximize", "max" => Maximize;
        "almost-maximize", "Almost Maximize", "fill with margins" => tile(6, 6, 114, 114);
        "reasonable-size", "Reasonable Size", "comfortable size" => tile(18, 18, 102, 102);
        "maximize-height", "Maximize Height", "fill vertically" => MaxHeight;
        "maximize-width", "Maximize Width", "fill horizontally" => MaxWidth;
        "center", "Center", "center window" => Move(Center, Center);
        "larger", "Larger", "grow window" => Grow(1);
        "smaller", "Smaller", "shrink window" => Grow(-1);
        "undo", "Restore Previous Size and Position", "undo window placement" => Undo;
        "move-left", "Move Left", "left edge" => Move(Start, Keep);
        "move-right", "Move Right", "right edge" => Move(End, Keep);
        "move-up", "Move Up", "top edge" => Move(Keep, Start);
        "move-down", "Move Down", "bottom edge" => Move(Keep, End);
        "move-top-left", "Move to Top Left", "top left corner" => Move(Start, Start);
        "move-top-right", "Move to Top Right", "top right corner" => Move(End, Start);
        "move-bottom-left", "Move to Bottom Left", "bottom left corner" => Move(Start, End);
        "move-bottom-right", "Move to Bottom Right", "bottom right corner" => Move(End, End);
    }
    "Display Management" {
        "next-display", "Move to Next Display", "next display" => DisplayStep(1);
        "previous-display", "Move to Previous Display", "previous display" => DisplayStep(-1);
        "minimize-display", "Minimize Windows on This Display", "show desktop on display" => MinimizeDisplay;
    }
    "Window State" {
        "minimize", "Minimize Window", "min" => Minimize;
        "restore", "Restore Window", "restore" => Restore;
        "toggle-maximize", "Toggle Maximize", "toggle zoom" => ToggleMaximize;
        "topmost", "Toggle Always on Top", "pin window" => ToggleTopmost;
        "close", "Close Window", "request close" => Close;
    }
    "Window Navigation" {
        "focus-next", "Focus Next Window", "next window" => FocusStep { step: 1, same_app: false };
        "focus-previous", "Focus Previous Window", "previous window" => FocusStep { step: -1, same_app: false };
        "focus-app-next", "Focus Next App Window", "next app window" => FocusStep { step: 1, same_app: true };
        "focus-app-previous", "Focus Previous App Window", "previous app window" => FocusStep { step: -1, same_app: true };
    }
}

pub fn command(id: &str) -> Option<&'static Definition> {
    COMMANDS.iter().find(|definition| definition.id == id)
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_regions_fit_the_work_area_and_have_unique_ids() {
        let work = WorkArea::new(-1099, -1801, 1099, 1801);
        let mut ids = std::collections::HashSet::new();
        for definition in COMMANDS {
            assert!(ids.insert(definition.id));
            if let Tile(region) = definition.operation {
                let bounds = region.bounds(work, Gaps::default());
                assert_eq!(bounds.clamped_to(work), bounds, "{}", definition.title);
                assert!(bounds.width > 0 && bounds.height > 0);
            }
        }
    }

    #[test]
    fn adjacent_regions_share_rounding_and_one_odd_gap() {
        let work = WorkArea::new(-101, -90, 101, 90);
        let gaps = Gaps {
            horizontal: 7,
            edge_horizontal: 3,
            ..Gaps::default()
        };
        let Tile(left) = command("left-half").unwrap().operation else {
            panic!()
        };
        let Tile(right) = command("right-half").unwrap().operation else {
            panic!()
        };
        let left = left.bounds(work, gaps);
        let right = right.bounds(work, gaps);
        assert_eq!(left.x, -98);
        assert_eq!(right.x + right.width as i32, -3);
        assert_eq!(right.x - left.x - left.width as i32, 7);
    }

    #[test]
    fn pixel_preset_anchors_in_a_negative_portrait_work_area() {
        let work = WorkArea::new(-1000, -1500, 1000, 1460);
        let geometry = PresetGeometry::Pixels {
            rect: [-10, -15, 500, 800],
            anchor: alignment("Bottom Right").unwrap(),
        };
        let gaps = Gaps {
            edge_horizontal: 20,
            edge_vertical: 30,
            ..Gaps::default()
        };
        assert_eq!(
            geometry.bounds(work, gaps),
            WindowBounds::new(-530, -885, 500, 800)
        );
    }

    #[test]
    fn capturing_a_fractional_layout_reuses_the_same_normalized_edges() {
        let work = WorkArea::new(-2049, -145, 2049, 1001);
        for definition in COMMANDS {
            if let Tile(region) = definition.operation {
                assert_eq!(
                    Region::capture(region.bounds(work, Gaps::default()), work),
                    region,
                    "{}",
                    definition.title
                );
            }
        }
    }
}
