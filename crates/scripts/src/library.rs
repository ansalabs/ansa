//! In-memory script library, deterministic search and versioned JSON import.
//!
//! Import is atomic: a payload is fully parsed and validated into a temporary
//! map before a library is returned, so a corrupt entry cannot leave a
//! half-loaded library behind.

use std::collections::BTreeMap;

use ansa_search::{normalize, tokens};
use serde::{Deserialize, Serialize};

use crate::SCRIPT_SCHEMA_VERSION;
use crate::error::ScriptError;
use crate::model::{MAX_LIBRARY_PAYLOAD_BYTES, MAX_QUERY_CHARS, MAX_SCRIPTS, Script, ScriptId};

/// Maximum search results returned in one call.
pub const MAX_SEARCH_RESULTS: usize = 512;

/// One ranked script search hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptMatch {
    /// The matched script.
    pub script: Script,
    /// Deterministic relevance score (higher is better).
    pub score: u32,
}

/// An in-memory, deterministically ordered script library.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScriptLibrary {
    scripts: BTreeMap<ScriptId, Script>,
}

impl ScriptLibrary {
    /// Creates an empty library.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of stored scripts.
    #[must_use]
    pub fn len(&self) -> usize {
        self.scripts.len()
    }

    /// Whether the library has no scripts.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.scripts.is_empty()
    }

    /// Looks up one script by identity.
    #[must_use]
    pub fn get(&self, id: &ScriptId) -> Option<&Script> {
        self.scripts.get(id)
    }

    /// Whether the library contains an identity.
    #[must_use]
    pub fn contains(&self, id: &ScriptId) -> bool {
        self.scripts.contains_key(id)
    }

    /// Iterates scripts in stable identity order.
    pub fn iter(&self) -> impl Iterator<Item = &Script> {
        self.scripts.values()
    }

    /// Inserts a new script, failing on a duplicate identity.
    pub fn insert(&mut self, script: Script) -> Result<(), ScriptError> {
        script.validate()?;
        if self.scripts.contains_key(&script.id) {
            return Err(ScriptError::DuplicateScript {
                id: script.id.to_string(),
            });
        }
        if self.scripts.len() >= MAX_SCRIPTS {
            return Err(ScriptError::LibraryFull { limit: MAX_SCRIPTS });
        }
        self.scripts.insert(script.id.clone(), script);
        Ok(())
    }

    /// Replaces an existing script. Returns `false` when the identity is absent.
    pub fn update(&mut self, script: Script) -> Result<bool, ScriptError> {
        script.validate()?;
        if !self.scripts.contains_key(&script.id) {
            return Ok(false);
        }
        self.scripts.insert(script.id.clone(), script);
        Ok(true)
    }

    /// Inserts or replaces a script. Returns `true` when an entry was replaced.
    ///
    /// A new entry is rejected when the library is full.
    pub fn upsert(&mut self, script: Script) -> Result<bool, ScriptError> {
        script.validate()?;
        let replaced = self.scripts.contains_key(&script.id);
        if !replaced && self.scripts.len() >= MAX_SCRIPTS {
            return Err(ScriptError::LibraryFull { limit: MAX_SCRIPTS });
        }
        self.scripts.insert(script.id.clone(), script);
        Ok(replaced)
    }

    /// Removes and returns a script.
    pub fn remove(&mut self, id: &ScriptId) -> Option<Script> {
        self.scripts.remove(id)
    }

    /// Removes every script.
    pub fn clear(&mut self) {
        self.scripts.clear();
    }

    /// Deterministic, bounded search over name, keyword, description and
    /// program.
    ///
    /// An empty query returns every script ordered by normalized name then
    /// identity. A non-empty query ranks an exact name/keyword match first,
    /// then prefixes, substrings, all-token matches and finally a name
    /// subsequence. Ties break by normalized name then identity.
    pub fn search(&self, query: &str, limit: usize) -> Vec<ScriptMatch> {
        let limit = limit.min(MAX_SEARCH_RESULTS);
        if limit == 0 {
            return Vec::new();
        }

        let query: String = query.chars().take(MAX_QUERY_CHARS).collect();
        let normalized_query = normalize(&query);
        let query_tokens = tokens(&query);

        let mut matches: Vec<ScriptMatch> = self
            .scripts
            .values()
            .filter_map(|script| {
                let score = score_script(script, &normalized_query, &query_tokens);
                if normalized_query.is_empty() || score > 0 {
                    Some(ScriptMatch {
                        script: script.clone(),
                        score,
                    })
                } else {
                    None
                }
            })
            .collect();

        matches.sort_by(|left, right| {
            right
                .score
                .cmp(&left.score)
                .then_with(|| normalize(&left.script.name).cmp(&normalize(&right.script.name)))
                .then_with(|| left.script.id.cmp(&right.script.id))
        });
        matches.truncate(limit);
        matches
    }

    /// Serializes the library as a versioned, bounded JSON payload.
    ///
    /// Scripts are written in stable identity order.
    pub fn to_payload_json(&self) -> Result<String, ScriptError> {
        for script in self.scripts.values() {
            script.validate()?;
        }
        let scripts: Vec<&Script> = self.scripts.values().collect();
        let envelope = LibraryEnvelopeRef {
            version: SCRIPT_SCHEMA_VERSION,
            scripts,
        };
        let payload =
            serde_json::to_string(&envelope).map_err(|_| ScriptError::CorruptPayload {
                reason: "script library could not be encoded",
            })?;
        if payload.len() > MAX_LIBRARY_PAYLOAD_BYTES {
            return Err(ScriptError::PayloadTooLarge {
                bytes: payload.len(),
                limit: MAX_LIBRARY_PAYLOAD_BYTES,
            });
        }
        Ok(payload)
    }

    /// Parses and validates a complete library payload atomically.
    pub fn from_payload_json(payload: &str) -> Result<Self, ScriptError> {
        if payload.len() > MAX_LIBRARY_PAYLOAD_BYTES {
            return Err(ScriptError::PayloadTooLarge {
                bytes: payload.len(),
                limit: MAX_LIBRARY_PAYLOAD_BYTES,
            });
        }
        let envelope: LibraryEnvelope =
            serde_json::from_str(payload).map_err(|_| ScriptError::CorruptPayload {
                reason: "script library payload is not valid JSON for the schema",
            })?;
        if envelope.version != SCRIPT_SCHEMA_VERSION {
            return Err(ScriptError::UnsupportedVersion {
                found: envelope.version,
                expected: SCRIPT_SCHEMA_VERSION,
            });
        }
        if envelope.scripts.len() > MAX_SCRIPTS {
            return Err(ScriptError::LibraryFull { limit: MAX_SCRIPTS });
        }

        let mut scripts = BTreeMap::new();
        for script in envelope.scripts {
            script.validate()?;
            if scripts.insert(script.id.clone(), script).is_some() {
                return Err(ScriptError::CorruptPayload {
                    reason: "script library payload contains a duplicate id",
                });
            }
        }
        Ok(Self { scripts })
    }
}

#[derive(Serialize)]
struct LibraryEnvelopeRef<'a> {
    version: u32,
    scripts: Vec<&'a Script>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LibraryEnvelope {
    version: u32,
    #[serde(default)]
    scripts: Vec<Script>,
}

fn score_script(script: &Script, query: &str, query_tokens: &[String]) -> u32 {
    if query.is_empty() {
        return 0;
    }

    let name = normalize(&script.name);
    let keyword = script.keyword.as_deref().map(normalize).unwrap_or_default();
    let description = normalize(&script.description);
    let program = normalize(&script.program);

    if name == query {
        1000
    } else if !keyword.is_empty() && keyword == query {
        950
    } else if name.starts_with(query) {
        850
    } else if !keyword.is_empty() && keyword.starts_with(query) {
        800
    } else if name.contains(query) {
        700
    } else if !keyword.is_empty() && keyword.contains(query) {
        650
    } else if description.contains(query) {
        500
    } else if program.contains(query) {
        450
    } else {
        let haystack = format!("{name} {keyword} {description} {program}");
        let all_tokens = !query_tokens.is_empty()
            && query_tokens
                .iter()
                .all(|token| haystack.contains(token.as_str()));
        if all_tokens {
            400u32.saturating_add((query_tokens.len() as u32).min(50))
        } else if is_subsequence(query, &name) {
            200
        } else {
            0
        }
    }
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    let mut chars = haystack.chars();
    for character in needle.chars() {
        loop {
            match chars.next() {
                Some(candidate) if candidate == character => break,
                Some(_) => {}
                None => return false,
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn script(id: &str, name: &str) -> Script {
        Script::new(ScriptId::new(id).unwrap(), name, "cargo").unwrap()
    }

    #[test]
    fn crud_is_ordered_and_duplicate_safe() {
        let mut library = ScriptLibrary::new();
        assert!(library.is_empty());

        library.insert(script("b", "Second")).unwrap();
        library.insert(script("a", "First")).unwrap();
        assert_eq!(library.len(), 2);
        assert_eq!(
            library
                .iter()
                .map(|script| script.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        assert!(library.get(&ScriptId::new("a").unwrap()).is_some());

        assert!(matches!(
            library.insert(script("a", "Duplicate")),
            Err(ScriptError::DuplicateScript { .. })
        ));
        assert!(!library.update(script("missing", "Missing")).unwrap());
        assert!(library.update(script("a", "Updated")).unwrap());
        assert_eq!(
            library.get(&ScriptId::new("a").unwrap()).unwrap().name,
            "Updated"
        );

        assert!(library.remove(&ScriptId::new("a").unwrap()).is_some());
        assert!(library.remove(&ScriptId::new("a").unwrap()).is_none());
        library.clear();
        assert!(library.is_empty());
    }

    #[test]
    fn upsert_reports_replacement() {
        let mut library = ScriptLibrary::new();
        assert!(!library.upsert(script("one", "One")).unwrap());
        assert!(library.upsert(script("one", "Replaced")).unwrap());
        assert_eq!(library.len(), 1);
        assert_eq!(
            library.get(&ScriptId::new("one").unwrap()).unwrap().name,
            "Replaced"
        );
    }

    #[test]
    fn search_is_deterministic_and_bounded() {
        let mut library = ScriptLibrary::new();
        let mut build = script("build", "Build");
        build.keyword = Some("bp".to_owned());
        let deploy = script("deploy", "Deploy");
        let server = script("server", "Build server");
        library.insert(build).unwrap();
        library.insert(deploy).unwrap();
        library.insert(server).unwrap();

        let hits = library.search("build", 10);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].script.id.as_str(), "build");
        assert_eq!(hits[1].script.id.as_str(), "server");
        assert!(hits[0].score > hits[1].score);

        let hits = library.search("bp", 10);
        assert_eq!(hits[0].script.id.as_str(), "build");

        let empty = library.search("", 10);
        assert_eq!(empty.len(), 3);
        assert_eq!(empty[0].script.id.as_str(), "build");
        assert_eq!(empty[1].script.id.as_str(), "server");

        let limited = library.search("", 1);
        assert_eq!(limited.len(), 1);
        assert!(library.search("build", 0).is_empty());
        assert!(library.search("zzzz-not-present", 10).is_empty());
    }

    #[test]
    fn payload_round_trip_preserves_library() {
        let mut library = ScriptLibrary::new();
        let mut one = script("one", "One");
        one.args = vec!["--flag".to_owned()];
        one.env = BTreeMap::from([("A".to_owned(), "B".to_owned())]);
        library.insert(one).unwrap();
        library.insert(script("two", "Two")).unwrap();

        let payload = library.to_payload_json().unwrap();
        let decoded = ScriptLibrary::from_payload_json(&payload).unwrap();
        assert_eq!(decoded, library);
        assert!(payload.starts_with("{\"version\":1,\"scripts\":["));
    }

    #[test]
    fn payload_import_rejects_corrupt_duplicate_and_oversized_values() {
        assert!(ScriptLibrary::from_payload_json("nope").is_err());
        assert!(
            ScriptLibrary::from_payload_json(&"x".repeat(MAX_LIBRARY_PAYLOAD_BYTES + 1)).is_err()
        );
        assert!(ScriptLibrary::from_payload_json(r#"{"version":9,"scripts":[]}"#).is_err());

        let one = script("one", "One").to_payload_json().unwrap();
        let script_json = one
            .strip_prefix("{\"version\":1,\"script\":")
            .and_then(|tail| tail.strip_suffix('}'))
            .expect("documented payload shape");
        let duplicate = format!(r#"{{"version":1,"scripts":[{script_json},{script_json}]}}"#);
        assert!(matches!(
            ScriptLibrary::from_payload_json(&duplicate),
            Err(ScriptError::CorruptPayload { .. })
        ));

        assert!(
            ScriptLibrary::from_payload_json(r#"{"version":1,"scripts":[],"extra":true}"#).is_err()
        );
    }
}
