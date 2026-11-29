//! Durable script composition over the generic record API.
//!
//! The script crate owns validation, library ordering and supervised
//! execution. This module stores each script as a `feature.script` generic
//! record with compare-and-swap revisions. Arguments and environment values are
//! plaintext user data; they must not contain secrets.

use std::collections::BTreeMap;
use std::hash::{BuildHasher, Hasher};

use ansa_scripts::{Script, ScriptError, ScriptId, ScriptLibrary};

use crate::records::{FeatureRecordKind, SCRIPT_RECORD_KIND};
use crate::{AlphaError, DailyDriver};

fn script_error(error: ScriptError) -> AlphaError {
    AlphaError::Script(error.to_string())
}

/// Generates an opaque, bounded script identity.
fn new_script_id(now: u64, salt: &str) -> ScriptId {
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(now);
    hasher.write(salt.as_bytes());
    hasher.write_u32(std::process::id());
    ScriptId::new(format!("{:016x}{:016x}", hasher.finish(), now)).expect("generated script id")
}

/// Loaded scripts plus the durable revision of each record.
#[derive(Debug, Default)]
pub struct ScriptService {
    library: ScriptLibrary,
    revisions: BTreeMap<String, u64>,
    warning: Option<String>,
}

impl ScriptService {
    /// Loads every stored script. Individual corrupt records are skipped and
    /// reported through [`ScriptService::warning`].
    pub fn load(driver: &DailyDriver) -> Result<Self, AlphaError> {
        let mut service = Self::default();
        service.reload(driver)?;
        Ok(service)
    }

    /// Rebuilds the in-memory library from disk.
    pub fn reload(&mut self, driver: &DailyDriver) -> Result<(), AlphaError> {
        let records = driver.list_feature_records(FeatureRecordKind::Script)?;
        let mut library = ScriptLibrary::new();
        let mut revisions = BTreeMap::new();
        let mut skipped = 0usize;
        for record in records {
            let Some(local) = record.id.strip_prefix(&format!("{SCRIPT_RECORD_KIND}:")) else {
                skipped += 1;
                continue;
            };
            let Ok(script) = Script::from_payload_json(&record.payload_json) else {
                skipped += 1;
                continue;
            };
            if script.id.as_str() != local || library.insert(script).is_err() {
                skipped += 1;
                continue;
            }
            revisions.insert(local.to_owned(), record.revision);
        }
        self.library = library;
        self.revisions = revisions;
        self.warning = (skipped > 0).then(|| {
            format!(
                "{skipped} stored script record{} were skipped as invalid or duplicate",
                if skipped == 1 { "" } else { "s" }
            )
        });
        Ok(())
    }

    /// Non-fatal load warning, if any.
    pub fn warning(&self) -> Option<&str> {
        self.warning.as_deref()
    }

    /// Current in-memory library.
    pub fn library(&self) -> &ScriptLibrary {
        &self.library
    }

    /// Creates and persists a script.
    pub fn create(
        &mut self,
        driver: &DailyDriver,
        name: impl Into<String>,
        program: impl Into<String>,
        args: Vec<String>,
        now: u64,
    ) -> Result<Script, AlphaError> {
        let name = name.into();
        let program = program.into();
        let salt = format!("{name}\0{program}\0{}", args.join("\0"));
        let id = new_script_id(now, &salt);
        let script = Script::new(id, name, program)
            .and_then(|script| script.with_args(args))
            .map_err(script_error)?;
        let local = script.id.as_str().to_owned();
        let payload = script.to_payload_json().map_err(script_error)?;
        match driver.create_feature_record(FeatureRecordKind::Script, &local, &payload) {
            Ok(record) => {
                self.revisions.insert(local, record.revision);
                self.library.insert(script.clone()).map_err(script_error)?;
                Ok(script)
            }
            Err(error) => Err(error),
        }
    }

    /// Creates a fully authored script, including keyword, working directory
    /// and description.
    #[allow(clippy::too_many_arguments)] // Mirrors the editable script fields.
    pub fn create_with(
        &mut self,
        driver: &DailyDriver,
        name: impl Into<String>,
        keyword: Option<String>,
        program: impl Into<String>,
        args: Vec<String>,
        cwd: Option<std::path::PathBuf>,
        description: impl Into<String>,
        now: u64,
    ) -> Result<Script, AlphaError> {
        let name = name.into();
        let program = program.into();
        let description = description.into();
        let salt = format!(
            "{name}\0{program}\0{}\0{}\0{description}",
            args.join("\0"),
            keyword.as_deref().unwrap_or_default()
        );
        let id = new_script_id(now, &salt);
        let script = Script::new(id, name, program)
            .and_then(|script| script.with_args(args))
            .and_then(|script| match keyword {
                Some(keyword) => script.with_keyword(keyword),
                None => Ok(script),
            })
            .and_then(|script| match cwd {
                Some(cwd) => script.with_cwd(cwd),
                None => Ok(script),
            })
            .and_then(|script| script.with_description(description))
            .map_err(script_error)?;
        let local = script.id.as_str().to_owned();
        let payload = script.to_payload_json().map_err(script_error)?;
        match driver.create_feature_record(FeatureRecordKind::Script, &local, &payload) {
            Ok(record) => {
                self.revisions.insert(local, record.revision);
                self.library.insert(script.clone()).map_err(script_error)?;
                Ok(script)
            }
            Err(error) => Err(error),
        }
    }

    /// Replaces a stored script.
    pub fn update(&mut self, driver: &DailyDriver, script: Script) -> Result<Script, AlphaError> {
        script.validate().map_err(script_error)?;
        let local = script.id.as_str().to_owned();
        let previous = self
            .library
            .get(&script.id)
            .cloned()
            .ok_or_else(|| AlphaError::Script("script does not exist".to_owned()))?;
        let payload = script.to_payload_json().map_err(script_error)?;
        let revision = match self.revisions.get(&local).copied() {
            Some(revision) => revision,
            None => {
                driver
                    .get_feature_record(FeatureRecordKind::Script, &local)?
                    .ok_or_else(|| {
                        AlphaError::Script("script record is missing from storage".to_owned())
                    })?
                    .revision
            }
        };
        match driver.update_feature_record(FeatureRecordKind::Script, &local, &payload, revision) {
            Ok(record) => {
                self.revisions.insert(local, record.revision);
                self.library.upsert(script.clone()).map_err(script_error)?;
                Ok(script)
            }
            Err(error) => {
                let _ = self.library.upsert(previous);
                Err(error)
            }
        }
    }

    /// Deletes a stored script.
    pub fn delete(&mut self, driver: &DailyDriver, id: &ScriptId) -> Result<bool, AlphaError> {
        let local = id.as_str().to_owned();
        let revision = match self.revisions.get(&local).copied() {
            Some(revision) => revision,
            None => match driver.get_feature_record(FeatureRecordKind::Script, &local)? {
                Some(record) => record.revision,
                None => return Ok(false),
            },
        };
        let deleted =
            driver.delete_feature_record(FeatureRecordKind::Script, &local, Some(revision))?;
        if deleted {
            self.library.remove(id);
            self.revisions.remove(&local);
        }
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_round_trip_through_generic_records() {
        let directory = tempfile::tempdir().expect("tempdir");
        let driver = DailyDriver::open_storage_only(directory.path()).expect("open driver");
        let mut service = ScriptService::load(&driver).expect("load");
        let script = service
            .create(
                &driver,
                "Echo",
                "cmd",
                vec!["/C".into(), "echo hi".into()],
                1,
            )
            .expect("create");
        assert_eq!(service.library().len(), 1);

        let reloaded = ScriptService::load(&driver).expect("reload");
        assert_eq!(reloaded.library().len(), 1);
        assert_eq!(
            reloaded.library().get(&script.id).expect("stored").program,
            "cmd"
        );

        let mut updated = script.clone();
        updated.name = "Echo twice".into();
        service.update(&driver, updated).expect("update");
        let reloaded = ScriptService::load(&driver).expect("reload after update");
        assert_eq!(
            reloaded.library().get(&script.id).expect("updated").name,
            "Echo twice"
        );

        assert!(service.delete(&driver, &script.id).expect("delete"));
        assert!(
            ScriptService::load(&driver)
                .expect("reload")
                .library()
                .is_empty()
        );
    }

    #[test]
    fn authored_scripts_keep_keyword_directory_and_description() {
        let directory = tempfile::tempdir().expect("tempdir");
        let driver = DailyDriver::open_storage_only(directory.path()).expect("open driver");
        let mut service = ScriptService::load(&driver).expect("load");
        let script = service
            .create_with(
                &driver,
                "Build",
                Some("bp".into()),
                "cargo",
                vec!["build".into(), "--workspace".into()],
                Some(directory.path().to_path_buf()),
                "Build every crate\nand report errors.",
                1,
            )
            .expect("create");
        let reloaded = ScriptService::load(&driver).expect("reload");
        let stored = reloaded.library().get(&script.id).expect("stored");
        assert_eq!(stored.name, "Build");
        assert_eq!(stored.keyword.as_deref(), Some("bp"));
        assert_eq!(stored.args, ["build", "--workspace"]);
        assert_eq!(stored.cwd.as_deref(), Some(directory.path()));
        assert!(stored.description.contains("report errors"));
    }

    #[test]
    fn invalid_script_records_are_skipped_with_a_warning() {
        let directory = tempfile::tempdir().expect("tempdir");
        let driver = DailyDriver::open_storage_only(directory.path()).expect("open driver");
        driver
            .create_feature_record(FeatureRecordKind::Script, "broken", r#"{"version":9}"#)
            .expect("plant corrupt record");
        let service = ScriptService::load(&driver).expect("load");
        assert!(service.library().is_empty());
        assert!(service.warning().is_some());
    }
}
