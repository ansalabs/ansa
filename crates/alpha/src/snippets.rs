//! Durable snippet composition over the generic record API.
//!
//! The snippet crate owns parsing, validation, search and insertion. This
//! module only loads and saves each snippet as a `feature.snippet` generic
//! record with compare-and-swap revisions. It is deliberately headless so the
//! CLI, the desktop shell and tests use the same persistence path.
//!
//! Snippet bodies are user content. Generic records are **unencrypted** until
//! the encrypted-record layer exists, so secrets must not be stored here.

use std::collections::BTreeMap;

use ansa_snippets::{Snippet, SnippetError, SnippetId, SnippetLibrary};

use crate::records::{FeatureRecordKind, SNIPPET_RECORD_KIND};
use crate::{AlphaError, DailyDriver};

fn snippet_error(error: SnippetError) -> AlphaError {
    AlphaError::Snippet(error.to_string())
}

/// Loaded snippets plus the durable revision of each record.
#[derive(Debug, Default)]
pub struct SnippetService {
    library: SnippetLibrary,
    revisions: BTreeMap<String, u64>,
    warning: Option<String>,
}

impl SnippetService {
    /// Loads every stored snippet. Individual corrupt records are skipped and
    /// reported through [`SnippetService::warning`]; a storage read failure is
    /// returned.
    pub fn load(driver: &DailyDriver) -> Result<Self, AlphaError> {
        let mut service = Self::default();
        service.reload(driver)?;
        Ok(service)
    }

    /// Rebuilds the in-memory library from disk.
    pub fn reload(&mut self, driver: &DailyDriver) -> Result<(), AlphaError> {
        let records = driver.list_feature_records(FeatureRecordKind::Snippet)?;
        let mut library = SnippetLibrary::new();
        let mut revisions = BTreeMap::new();
        let mut skipped = 0usize;
        for record in records {
            let Some(local) = record.id.strip_prefix(&format!("{SNIPPET_RECORD_KIND}:")) else {
                skipped += 1;
                continue;
            };
            let Ok(snippet) = Snippet::from_payload_json(&record.payload_json) else {
                skipped += 1;
                continue;
            };
            if snippet.id().as_str() != local || library.insert_loaded(snippet).is_err() {
                skipped += 1;
                continue;
            }
            revisions.insert(local.to_owned(), record.revision);
        }
        self.library = library;
        self.revisions = revisions;
        self.warning = (skipped > 0).then(|| {
            format!(
                "{skipped} stored snippet record{} were skipped as invalid or duplicate",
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
    pub fn library(&self) -> &SnippetLibrary {
        &self.library
    }

    /// Creates and persists a snippet.
    pub fn create(
        &mut self,
        driver: &DailyDriver,
        name: impl Into<String>,
        keyword: Option<String>,
        body: impl Into<String>,
        tags: impl IntoIterator<Item = impl Into<String>>,
        now: u64,
    ) -> Result<Snippet, AlphaError> {
        let tags: Vec<String> = tags.into_iter().map(Into::into).collect();
        let snippet = self
            .library
            .create(name, keyword, body, tags, now)
            .map_err(snippet_error)?;
        let local = snippet.id().as_str().to_owned();
        let payload = snippet.to_payload_json().map_err(snippet_error)?;
        match driver.create_feature_record(FeatureRecordKind::Snippet, &local, &payload) {
            Ok(record) => {
                self.revisions.insert(local, record.revision);
                Ok(snippet)
            }
            Err(error) => {
                let id = snippet.id().clone();
                self.library.delete(&id);
                Err(error)
            }
        }
    }

    /// Revises and persists an existing snippet.
    #[allow(clippy::too_many_arguments)] // Mirrors the editable snippet fields.
    pub fn update(
        &mut self,
        driver: &DailyDriver,
        id: &SnippetId,
        name: impl Into<String>,
        keyword: Option<String>,
        body: impl Into<String>,
        tags: impl IntoIterator<Item = impl Into<String>>,
        now: u64,
    ) -> Result<Snippet, AlphaError> {
        let tags: Vec<String> = tags.into_iter().map(Into::into).collect();
        let previous = self
            .library
            .get(id)
            .cloned()
            .ok_or_else(|| AlphaError::Snippet("snippet does not exist".to_owned()))?;
        let updated = self
            .library
            .update(id, name, keyword, body, tags, now)
            .map_err(snippet_error)?;
        let local = id.as_str().to_owned();
        let payload = updated.to_payload_json().map_err(snippet_error)?;
        let revision = match self.revisions.get(&local).copied() {
            Some(revision) => revision,
            None => {
                driver
                    .get_feature_record(FeatureRecordKind::Snippet, &local)?
                    .ok_or_else(|| {
                        AlphaError::Snippet("snippet record is missing from storage".to_owned())
                    })?
                    .revision
            }
        };
        match driver.update_feature_record(FeatureRecordKind::Snippet, &local, &payload, revision) {
            Ok(record) => {
                self.revisions.insert(local, record.revision);
                Ok(updated)
            }
            Err(error) => {
                // Put the previous value back so the in-memory library matches
                // the durable record after a failed write.
                self.library.delete(id);
                let _ = self.library.insert_loaded(previous);
                Err(error)
            }
        }
    }

    /// Deletes a stored snippet.
    pub fn delete(&mut self, driver: &DailyDriver, id: &SnippetId) -> Result<bool, AlphaError> {
        let local = id.as_str().to_owned();
        let revision = match self.revisions.get(&local).copied() {
            Some(revision) => revision,
            None => match driver.get_feature_record(FeatureRecordKind::Snippet, &local)? {
                Some(record) => record.revision,
                None => return Ok(false),
            },
        };
        let deleted =
            driver.delete_feature_record(FeatureRecordKind::Snippet, &local, Some(revision))?;
        if deleted {
            self.library.delete(id);
            self.revisions.remove(&local);
        }
        Ok(deleted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(directory: &std::path::Path) -> (DailyDriver, SnippetService) {
        let driver = DailyDriver::open_storage_only(directory).expect("open driver");
        let service = SnippetService::load(&driver).expect("load snippets");
        (driver, service)
    }

    #[test]
    fn snippets_round_trip_through_generic_records() {
        let directory = tempfile::tempdir().expect("tempdir");
        let (driver, mut service) = service(directory.path());
        let created = service
            .create(
                &driver,
                "Greeting",
                Some("hi".into()),
                "Hello {date}",
                ["work"],
                10,
            )
            .expect("create");
        assert_eq!(service.library().len(), 1);

        let reloaded = SnippetService::load(&driver).expect("reload");
        assert_eq!(reloaded.library().len(), 1);
        let stored = reloaded
            .library()
            .get(created.id())
            .expect("stored snippet");
        assert_eq!(stored.body(), "Hello {date}");
        assert_eq!(stored.keyword(), Some("hi"));
        assert!(reloaded.warning().is_none());

        let updated = service
            .update(
                &driver,
                created.id(),
                "Greeting",
                Some("hi".into()),
                "Hello {datetime}",
                ["work", "demo"],
                11,
            )
            .expect("update");
        assert_eq!(updated.body(), "Hello {datetime}");
        let reloaded = SnippetService::load(&driver).expect("reload after update");
        assert_eq!(
            reloaded
                .library()
                .get(created.id())
                .expect("updated snippet")
                .body(),
            "Hello {datetime}"
        );

        assert!(service.delete(&driver, created.id()).expect("delete"));
        assert!(
            SnippetService::load(&driver)
                .expect("reload")
                .library()
                .is_empty()
        );
    }

    #[test]
    fn invalid_records_are_skipped_with_a_warning() {
        let directory = tempfile::tempdir().expect("tempdir");
        let driver = DailyDriver::open_storage_only(directory.path()).expect("open driver");
        driver
            .create_feature_record(
                FeatureRecordKind::Snippet,
                "0123456789abcdef0123456789abcdef",
                r#"{"version":999}"#,
            )
            .expect("plant corrupt record");

        let mut service = SnippetService::load(&driver).expect("load");
        assert!(service.library().is_empty());
        assert!(service.warning().is_some());

        let _ = service
            .create(&driver, "Valid", None, "body", [] as [String; 0], 1)
            .expect("valid snippet still loads");
        let reloaded = SnippetService::load(&driver).expect("reload");
        assert_eq!(reloaded.library().len(), 1);
        assert!(reloaded.warning().is_some());
    }

    #[test]
    fn created_snippet_expands_placeholders_and_uses_the_shared_paste_path() {
        use ansa_clipboard::{InsertionConfig, InsertionOutcome, InsertionPolicy, PasteTarget};
        use ansa_snippets::PlaceholderContext;

        struct FakePaste {
            seen: Vec<String>,
        }
        impl PasteTarget for FakePaste {
            fn paste_text(
                &mut self,
                text: &str,
                _policy: InsertionPolicy,
                _config: InsertionConfig,
            ) -> InsertionOutcome {
                self.seen.push(text.to_owned());
                InsertionOutcome::Copied { sequence: 1 }
            }
        }

        let directory = tempfile::tempdir().expect("tempdir");
        let (driver, mut service) = service(directory.path());
        let created = service
            .create(
                &driver,
                "Greeting",
                Some("hi".into()),
                "Hello {date}",
                [] as [String; 0],
                0,
            )
            .expect("create");
        let snippet = service
            .library()
            .get(created.id())
            .expect("created snippet")
            .clone();
        let context = PlaceholderContext::new(0);
        let mut paste = FakePaste { seen: Vec::new() };
        let outcome = ansa_snippets::paste_snippet(
            &mut paste,
            &snippet,
            &context,
            InsertionPolicy::CopyOnly,
            InsertionConfig::default(),
        )
        .expect("paste");
        assert_eq!(outcome, InsertionOutcome::Copied { sequence: 1 });
        assert_eq!(paste.seen, vec!["Hello 1970-01-01".to_owned()]);
    }

    #[test]
    fn duplicate_keywords_are_rejected_without_a_second_record() {
        let directory = tempfile::tempdir().expect("tempdir");
        let (driver, mut service) = service(directory.path());
        service
            .create(
                &driver,
                "One",
                Some("dup".into()),
                "first",
                [] as [String; 0],
                1,
            )
            .expect("first");
        assert!(
            service
                .create(
                    &driver,
                    "Two",
                    Some("dup".into()),
                    "second",
                    [] as [String; 0],
                    2
                )
                .is_err()
        );
        assert_eq!(service.library().len(), 1);
        assert_eq!(
            driver
                .list_feature_records(FeatureRecordKind::Snippet)
                .expect("list")
                .len(),
            1
        );
    }
}
