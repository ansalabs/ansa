//! Durable, revisioned Window Management preferences and user definitions.

use std::collections::BTreeMap;

use ansa_platform_api::window::WorkArea;
use ansa_platform_api::window::management::{self, Gaps, Operation, Region};
use serde::{Deserialize, Serialize};

use crate::{DailyDriver, FeatureRecordKind};

const RECORD: &str = "settings";
const KIND: FeatureRecordKind = FeatureRecordKind::WindowManagement;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CommandPreferences {
    pub alias: String,
    pub hotkey: String,
    pub disabled: bool,
    pub favorite: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CustomCommand {
    pub name: String,
    /// Edges in 120ths of the monitor work area.
    pub edges: [u8; 4],
    #[serde(default)]
    pub pixels: Option<[i32; 4]>,
    #[serde(default)]
    pub input: Option<String>,
    #[serde(default)]
    pub anchor: String,
    #[serde(default)]
    pub display: Option<[i32; 4]>,
    #[serde(default)]
    pub ignore_gaps: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedLayout {
    pub name: String,
    pub windows: Vec<LayoutWindow>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LayoutWindow {
    pub app: String,
    pub title: String,
    pub display: [i32; 4],
    pub edges: [u8; 4],
    #[serde(default)]
    pub maximized: bool,
    #[serde(default)]
    pub launch: Option<String>,
    #[serde(default)]
    pub artwork: Option<String>,
}

impl LayoutWindow {
    fn operation(&self) -> Option<Operation> {
        let [x, y, width, height] = self.display;
        if width < 1 || height < 1 {
            return None;
        }
        Some(Operation::TileOnDisplay {
            region: Region::from_edges(self.edges)?,
            work: WorkArea::new(x, y, width as u32, height as u32),
            maximize: self.maximized,
        })
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowSettings {
    pub commands: BTreeMap<String, CommandPreferences>,
    pub presets: BTreeMap<String, CustomCommand>,
    pub layouts: BTreeMap<String, SavedLayout>,
    pub gaps_enabled: bool,
    /// Interior horizontal/vertical and screen horizontal/vertical gaps.
    pub gaps: [u16; 4],
    pub cycle_fractions: bool,
    pub cycle_displays: bool,
    pub scale_on_display: bool,
    pub almost_maximize: Option<[u8; 2]>,
    pub reasonable_size: Option<[u8; 2]>,
    pub resize_increment: Option<u16>,
    pub movement_increment: u16,
    next_id: u64,
}

impl WindowSettings {
    pub fn load(driver: &DailyDriver) -> Result<(Self, Option<u64>), String> {
        let record = driver
            .get_feature_record(KIND, RECORD)
            .map_err(|error| error.to_string())?;
        let Some(record) = record else {
            return Ok((Self::default(), None));
        };
        let settings: Self = serde_json::from_str(&record.payload_json)
            .map_err(|error| format!("Window settings could not be read: {error}"))?;
        Ok((settings, Some(record.revision)))
    }

    pub fn save(&self, driver: &DailyDriver, revision: Option<u64>) -> Result<u64, String> {
        let payload = serde_json::to_string(self).map_err(|error| error.to_string())?;
        let record = match revision {
            Some(revision) => driver.update_feature_record(KIND, RECORD, &payload, revision),
            None => driver.create_feature_record(KIND, RECORD, &payload),
        }
        .map_err(|error| error.to_string())?;
        Ok(record.revision)
    }

    pub fn allocate_id(&mut self, prefix: &str) -> String {
        self.next_id = self.next_id.saturating_add(1);
        format!("{prefix}-{}", self.next_id)
    }

    pub fn operation(&self, id: &str) -> Option<Operation> {
        if self.commands.get(id).is_some_and(|value| value.disabled) {
            return None;
        }
        let size = match id {
            "almost-maximize" => self.almost_maximize,
            "reasonable-size" => self.reasonable_size,
            _ => None,
        };
        if let Some([width, height]) = size {
            let w = (u16::from(width).min(100) * 3 / 5) as u8;
            let h = (u16::from(height).min(100) * 3 / 5) as u8;
            if let Some(region) = Region::from_edges([60 - w, 60 - h, 60 + w, 60 + h]) {
                return Some(Operation::Tile(region));
            }
        }
        management::command(id)
            .map(|definition| definition.operation)
            .or_else(|| {
                let preset = self.presets.get(id)?;
                let geometry = if let Some(rect) = preset.pixels {
                    management::PresetGeometry::Pixels {
                        rect,
                        anchor: management::alignment(&preset.anchor)?,
                    }
                } else {
                    management::PresetGeometry::Region(Region::from_edges(preset.edges)?)
                };
                let display = preset.display.and_then(|[x, y, w, h]| {
                    (w > 0 && h > 0).then(|| WorkArea::new(x, y, w as u32, h as u32))
                });
                Some(Operation::Preset {
                    geometry,
                    display,
                    use_gaps: !preset.ignore_gaps,
                })
            })
    }

    pub fn gaps(&self) -> Gaps {
        let [horizontal, vertical, edge_horizontal, edge_vertical] = self.gaps;
        if self.gaps_enabled {
            Gaps {
                horizontal,
                vertical,
                edge_horizontal,
                edge_vertical,
            }
        } else {
            Gaps::default()
        }
    }

    pub fn placement_preferences(&self) -> management::Preferences {
        management::Preferences {
            gaps: self.gaps(),
            cycle_fractions: self.cycle_fractions,
            cycle_displays: self.cycle_displays,
            scale_on_display: self.scale_on_display,
            resize_increment: self.resize_increment,
            movement_increment: self.movement_increment,
        }
    }
}

#[cfg(windows)]
pub fn capture_layout() -> Result<Vec<LayoutWindow>, String> {
    use ansa_platform_api::window::{WindowState, list_windows};
    use management::{capture_placement, capture_window, icon_source};
    let windows = list_windows().map_err(|error| error.to_string())?;
    Ok(windows
        .into_iter()
        .filter(|row| matches!(row.state, WindowState::Normal | WindowState::Maximized))
        .filter_map(|row| {
            let target = capture_window(row.id, row.pid)?;
            let (bounds, work, maximized) = capture_placement(&target).ok()?;
            Some(LayoutWindow {
                app: row.app,
                title: row.title,
                display: [work.x, work.y, work.width as i32, work.height as i32],
                edges: Region::capture(bounds, work).edges(),
                maximized,
                launch: None,
                artwork: icon_source(&target),
            })
        })
        .take(32)
        .collect())
}

/// Uses exact title matches where possible and never uses one live window twice.
#[cfg(windows)]
pub fn apply_layout(layout: &SavedLayout) -> Result<(), String> {
    use ansa_platform_api::window::{WindowOutcome, list_windows};
    use management::{Preferences, apply, capture_window};
    use std::collections::HashSet;
    use std::time::{Duration, Instant};

    let mut windows = list_windows().map_err(|error| error.to_string())?;
    let mut used = HashSet::new();
    let mut launched = HashSet::new();
    let mut failures = Vec::new();
    let mut applied = 0;
    let deadline = Instant::now() + Duration::from_secs(6);
    for entry in &layout.windows {
        let eligible = |row: &&ansa_platform_api::window::WindowInfo| {
            !used.contains(&row.id)
                && row.app.eq_ignore_ascii_case(&entry.app)
                && (entry.title.is_empty() || row.title.eq_ignore_ascii_case(&entry.title))
        };
        let label = if entry.title.is_empty() {
            &entry.app
        } else {
            &entry.title
        };
        if windows.iter().find(eligible).is_none()
            && !windows
                .iter()
                .any(|row| row.app.eq_ignore_ascii_case(&entry.app))
            && let Some(path) = &entry.launch
            && Instant::now() < deadline
            && launched.insert(entry.app.to_lowercase())
        {
            let path = std::path::Path::new(path);
            if !path.is_absolute()
                || !path
                    .extension()
                    .is_some_and(|value| value.eq_ignore_ascii_case("exe"))
            {
                failures.push(format!(
                    "{label}: launch path must be an absolute .exe path"
                ));
                continue;
            }
            if let Err(error) = std::process::Command::new(path).spawn() {
                failures.push(format!("{label}: launch failed ({error})"));
                continue;
            }
            let until = deadline.min(Instant::now() + Duration::from_secs(3));
            while Instant::now() < until {
                windows = list_windows().map_err(|error| error.to_string())?;
                if windows.iter().any(|row| eligible(&row)) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            if !windows.iter().any(|row| eligible(&row)) {
                failures.push(format!("{label}: timed out waiting for a matching window"));
                continue;
            }
        }
        let Some(row) = windows.iter().find(eligible) else {
            failures.push(format!("{label}: window not found"));
            continue;
        };
        let Some(target) = capture_window(row.id, row.pid) else {
            failures.push(format!("{label}: window disappeared"));
            continue;
        };
        used.insert(row.id);
        if entry.display[2] < 1 || entry.display[3] < 1 {
            failures.push(format!("{label}: invalid display"));
            continue;
        }
        let Some(operation) = entry.operation() else {
            failures.push(format!("{label}: invalid geometry"));
            continue;
        };
        match apply(&target, operation, Preferences::default()) {
            Ok(WindowOutcome::Applied) => applied += 1,
            Ok(outcome) => failures.push(format!("{label}: {outcome}")),
            Err(error) => failures.push(format!("{label}: {error}")),
        }
    }
    let Some(first) = failures.first() else {
        return Ok(());
    };
    Err(format!(
        "Layout applied to {applied}/{} windows. {first}",
        layout.windows.len()
    ))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn capture_unix_layout() -> Result<Vec<LayoutWindow>, String> {
    use ansa_platform_api::window::{WindowState, list_windows};

    #[cfg(target_os = "macos")]
    let areas = management::macos_work_areas();
    #[cfg(target_os = "linux")]
    let areas = management::x11_work_areas().map_err(|error| error.to_string())?;
    let windows = list_windows().map_err(|error| error.to_string())?;
    Ok(windows
        .into_iter()
        .filter_map(|row| {
            if row.app.is_empty()
                || !matches!(row.state, WindowState::Normal | WindowState::Maximized)
            {
                return None;
            }
            let index = ansa_platform_api::window::display_containing(row.bounds, &areas)?;
            let work = areas[index];
            Some(LayoutWindow {
                app: row.app,
                title: row.title,
                display: [
                    work.x,
                    work.y,
                    i32::try_from(work.width).ok()?,
                    i32::try_from(work.height).ok()?,
                ],
                edges: Region::capture(row.bounds, work).edges(),
                maximized: row.state == WindowState::Maximized,
                launch: None,
                artwork: None,
            })
        })
        .take(32)
        .collect())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn apply_unix_layout(layout: &SavedLayout) -> Result<(), String> {
    use ansa_platform_api::window::{WindowOutcome, list_windows};
    use std::collections::HashSet;

    let windows = list_windows().map_err(|error| error.to_string())?;
    let mut used = HashSet::new();
    let mut first_failure = None;
    let mut applied = 0;
    for entry in layout.windows.iter().take(32) {
        let candidates = windows.iter().filter(|row| {
            !used.contains(&row.id)
                && row.app.eq_ignore_ascii_case(&entry.app)
                && (entry.title.is_empty() || row.title == entry.title)
        });
        let mut candidates = candidates.take(2);
        let row = candidates.next().filter(|_| candidates.next().is_none());
        let Some((row, operation)) = row.zip(entry.operation()) else {
            first_failure.get_or_insert_with(|| {
                format!(
                    "{}: missing or ambiguous window, or invalid layout",
                    entry.app
                )
            });
            continue;
        };
        used.insert(row.id);
        let preferences = management::Preferences::default();
        #[cfg(target_os = "macos")]
        let outcome = management::apply_macos_placement(row.id, operation, preferences);
        #[cfg(target_os = "linux")]
        let outcome = management::capture_x11_window(row.id, row.pid).and_then(|target| {
            let target =
                target.ok_or(ansa_platform_api::window::WindowError::NotFound { id: row.id })?;
            management::apply_x11_with_preferences(&target, operation, preferences)
        });
        match outcome {
            Ok(WindowOutcome::Applied) => applied += 1,
            Ok(outcome) => {
                first_failure.get_or_insert_with(|| format!("{}: {outcome}", entry.app));
            }
            Err(error) => {
                first_failure.get_or_insert_with(|| format!("{}: {error}", entry.app));
            }
        }
    }
    let total = layout.windows.len();
    if applied == total && total != 0 {
        Ok(())
    } else {
        let reason = first_failure
            .as_deref()
            .unwrap_or("layout is empty or exceeds 32 windows");
        Err(format!(
            "Layout applied to {applied}/{total} windows. {reason}"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_settings_preserve_command_configuration_and_revision() {
        let directory = tempfile::tempdir().unwrap();
        let driver = DailyDriver::open(directory.path()).unwrap();
        let mut settings = WindowSettings::default();
        let custom = settings.allocate_id("custom");
        settings.presets.insert(
            custom.clone(),
            CustomCommand {
                name: "Centered document".into(),
                edges: [30, 15, 90, 105],
                pixels: None,
                input: Some("0, 0, 50, 75".into()),
                anchor: "Center".into(),
                display: None,
                ignore_gaps: false,
            },
        );
        settings.commands.insert(
            custom.clone(),
            CommandPreferences {
                alias: "document tile".into(),
                hotkey: "Ctrl+Alt+F8".into(),
                favorite: true,
                ..Default::default()
            },
        );
        let revision = settings.save(&driver, None).unwrap();
        drop(driver);

        let driver = DailyDriver::open(directory.path()).unwrap();
        let (mut loaded, loaded_revision) = WindowSettings::load(&driver).unwrap();
        assert_eq!(loaded_revision, Some(revision));
        assert_eq!(loaded.commands[&custom].alias, "document tile");
        assert_eq!(loaded.commands[&custom].hotkey, "Ctrl+Alt+F8");
        assert!(loaded.commands[&custom].favorite);
        assert_eq!(
            loaded
                .operation(&custom)
                .unwrap()
                .preview()
                .unwrap()
                .edges(),
            [30, 15, 90, 105]
        );
        loaded.commands.get_mut(&custom).unwrap().disabled = true;
        let next_revision = loaded.save(&driver, loaded_revision).unwrap();
        assert!(next_revision > revision);
        assert!(settings.save(&driver, loaded_revision).is_err());
        assert!(
            WindowSettings::load(&driver)
                .unwrap()
                .0
                .operation(&custom)
                .is_none()
        );
    }
}
