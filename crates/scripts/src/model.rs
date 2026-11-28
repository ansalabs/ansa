//! The bounded script domain model and its versioned JSON payload.
//!
//! A [`Script`] is a user-approved local command: a program and an argument
//! vector executed directly, never through a shell. Argument and environment
//! values are treated as sensitive for logging purposes: [`Script`]'s `Debug`
//! implementation prints counts instead of argument or environment values.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::SCRIPT_SCHEMA_VERSION;
use crate::error::ScriptError;

/// Maximum stored scripts in one library.
pub const MAX_SCRIPTS: usize = 1024;
/// Maximum serialized script payload (one script).
pub const MAX_SCRIPT_PAYLOAD_BYTES: usize = 256 * 1024;
/// Maximum serialized library payload.
pub const MAX_LIBRARY_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;
/// Maximum local identifier bytes.
pub const MAX_ID_BYTES: usize = 64;
/// Maximum display-name characters.
pub const MAX_NAME_CHARS: usize = 128;
/// Maximum keyword characters.
pub const MAX_KEYWORD_CHARS: usize = 64;
/// Maximum program path bytes.
pub const MAX_PROGRAM_BYTES: usize = 1024;
/// Maximum argument count.
pub const MAX_ARGS: usize = 128;
/// Maximum bytes in one argument.
pub const MAX_ARG_BYTES: usize = 4096;
/// Maximum bytes across all arguments.
pub const MAX_TOTAL_ARG_BYTES: usize = 32 * 1024;
/// Maximum environment entries.
pub const MAX_ENV_ENTRIES: usize = 64;
/// Maximum bytes in one environment key.
pub const MAX_ENV_KEY_BYTES: usize = 128;
/// Maximum bytes in one environment value.
pub const MAX_ENV_VALUE_BYTES: usize = 4096;
/// Maximum bytes across all environment keys and values.
pub const MAX_TOTAL_ENV_BYTES: usize = 64 * 1024;
/// Maximum working-directory bytes.
pub const MAX_CWD_BYTES: usize = 1024;
/// Maximum description characters.
pub const MAX_DESCRIPTION_CHARS: usize = 2048;
/// Maximum search query characters considered.
pub const MAX_QUERY_CHARS: usize = 128;

/// A stable, library-local script identity.
///
/// Allowed characters are ASCII alphanumerics plus `-`, `_` and `.`. The value
/// is used as the local part of a `feature.script:<id>` record identity.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ScriptId(String);

impl ScriptId {
    /// Validates and constructs a script identity.
    pub fn new(raw: impl Into<String>) -> Result<Self, ScriptError> {
        let raw = raw.into();
        if raw.is_empty() {
            return Err(invalid("id", "must not be empty"));
        }
        if raw.len() > MAX_ID_BYTES {
            return Err(invalid("id", "exceeds the identifier byte limit"));
        }
        if !raw
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        {
            return Err(invalid(
                "id",
                "may only contain ASCII letters, digits, '-', '_' and '.'",
            ));
        }
        Ok(Self(raw))
    }

    /// The validated local identifier.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for ScriptId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_tuple("ScriptId").field(&self.0).finish()
    }
}

impl fmt::Display for ScriptId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl FromStr for ScriptId {
    type Err = ScriptError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::new(value)
    }
}

impl TryFrom<String> for ScriptId {
    type Error = ScriptError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<ScriptId> for String {
    fn from(value: ScriptId) -> Self {
        value.0
    }
}

/// A user-approved local command definition.
///
/// Fields are public so authoring UIs can build a draft, but every consumer
/// must call [`Script::validate`] before persisting or running it. The library
/// and runner do this defensively.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Script {
    /// Stable local identity.
    pub id: ScriptId,
    /// Display name.
    pub name: String,
    /// Optional search keyword/alias.
    #[serde(default)]
    pub keyword: Option<String>,
    /// Program path or executable name. Run directly, never through a shell.
    pub program: String,
    /// Argument vector passed verbatim to the program.
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional working directory.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    /// Explicit environment overrides applied after the inherited allowlist.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Free-form description. May contain newlines.
    #[serde(default)]
    pub description: String,
}

impl Script {
    /// Creates a script with no arguments, working directory or environment
    /// overrides, after validating every field.
    pub fn new(
        id: ScriptId,
        name: impl Into<String>,
        program: impl Into<String>,
    ) -> Result<Self, ScriptError> {
        let script = Self {
            id,
            name: name.into(),
            keyword: None,
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            description: String::new(),
        };
        script.validate()?;
        Ok(script)
    }

    /// Sets the optional keyword and revalidates.
    pub fn with_keyword(mut self, keyword: impl Into<String>) -> Result<Self, ScriptError> {
        self.keyword = Some(keyword.into());
        self.validate()?;
        Ok(self)
    }

    /// Sets the argument vector and revalidates.
    pub fn with_args(mut self, args: Vec<String>) -> Result<Self, ScriptError> {
        self.args = args;
        self.validate()?;
        Ok(self)
    }

    /// Sets the working directory and revalidates.
    pub fn with_cwd(mut self, cwd: impl Into<PathBuf>) -> Result<Self, ScriptError> {
        self.cwd = Some(cwd.into());
        self.validate()?;
        Ok(self)
    }

    /// Replaces the environment overrides and revalidates.
    pub fn with_env(mut self, env: BTreeMap<String, String>) -> Result<Self, ScriptError> {
        self.env = env;
        self.validate()?;
        Ok(self)
    }

    /// Sets the description and revalidates.
    pub fn with_description(mut self, description: impl Into<String>) -> Result<Self, ScriptError> {
        self.description = description.into();
        self.validate()?;
        Ok(self)
    }

    /// Validates all bounded fields without changing the script.
    pub fn validate(&self) -> Result<(), ScriptError> {
        validate_text("name", &self.name, MAX_NAME_CHARS, false, false)?;
        if self.name.trim().is_empty() {
            return Err(invalid("name", "must not be only whitespace"));
        }

        if let Some(keyword) = &self.keyword {
            validate_text("keyword", keyword, MAX_KEYWORD_CHARS, false, false)?;
            if keyword.trim().is_empty() {
                return Err(invalid("keyword", "must not be only whitespace"));
            }
        }

        validate_bytes("program", &self.program, MAX_PROGRAM_BYTES, false)?;
        if self.program.trim().is_empty() {
            return Err(invalid("program", "must not be only whitespace"));
        }
        if contains_forbidden_line_break(&self.program) {
            return Err(invalid("program", "must not contain NUL or line breaks"));
        }

        if self.args.len() > MAX_ARGS {
            return Err(invalid("args", "too many arguments"));
        }
        let mut total_arg_bytes = 0usize;
        for argument in &self.args {
            if argument.len() > MAX_ARG_BYTES {
                return Err(invalid("args", "an argument exceeds the byte limit"));
            }
            if argument.contains('\0') || contains_forbidden_line_break(argument) {
                return Err(invalid(
                    "args",
                    "arguments must not contain NUL or line breaks",
                ));
            }
            total_arg_bytes = total_arg_bytes.saturating_add(argument.len());
        }
        if total_arg_bytes > MAX_TOTAL_ARG_BYTES {
            return Err(invalid("args", "total argument bytes exceed the limit"));
        }

        if let Some(cwd) = &self.cwd {
            let text = cwd.to_string_lossy();
            validate_bytes("cwd", &text, MAX_CWD_BYTES, false)?;
            if text.trim().is_empty() {
                return Err(invalid("cwd", "must not be empty"));
            }
            if contains_forbidden_line_break(&text) {
                return Err(invalid("cwd", "must not contain NUL or line breaks"));
            }
        }

        if self.env.len() > MAX_ENV_ENTRIES {
            return Err(invalid("env", "too many environment entries"));
        }
        let mut total_env_bytes = 0usize;
        for (key, value) in &self.env {
            if key.is_empty() {
                return Err(invalid("env", "environment keys must not be empty"));
            }
            if key.len() > MAX_ENV_KEY_BYTES {
                return Err(invalid("env", "an environment key exceeds the byte limit"));
            }
            if key.contains(['\0', '\n', '\r', '=']) {
                return Err(invalid(
                    "env",
                    "environment keys must not contain NUL, line breaks or '='",
                ));
            }
            if value.len() > MAX_ENV_VALUE_BYTES {
                return Err(invalid(
                    "env",
                    "an environment value exceeds the byte limit",
                ));
            }
            if value.contains('\0') {
                return Err(invalid("env", "environment values must not contain NUL"));
            }
            total_env_bytes = total_env_bytes
                .saturating_add(key.len())
                .saturating_add(value.len());
        }
        if total_env_bytes > MAX_TOTAL_ENV_BYTES {
            return Err(invalid("env", "total environment bytes exceed the limit"));
        }

        validate_text(
            "description",
            &self.description,
            MAX_DESCRIPTION_CHARS,
            true,
            true,
        )?;
        if self.description.contains('\0') {
            return Err(invalid("description", "must not contain NUL"));
        }
        Ok(())
    }

    /// Serializes this script as a versioned, bounded JSON payload.
    pub fn to_payload_json(&self) -> Result<String, ScriptError> {
        self.validate()?;
        let envelope = ScriptEnvelopeRef {
            version: SCRIPT_SCHEMA_VERSION,
            script: self,
        };
        let payload =
            serde_json::to_string(&envelope).map_err(|_| ScriptError::CorruptPayload {
                reason: "script could not be encoded",
            })?;
        if payload.len() > MAX_SCRIPT_PAYLOAD_BYTES {
            return Err(ScriptError::PayloadTooLarge {
                bytes: payload.len(),
                limit: MAX_SCRIPT_PAYLOAD_BYTES,
            });
        }
        Ok(payload)
    }

    /// Parses and validates one script from a versioned JSON payload.
    pub fn from_payload_json(payload: &str) -> Result<Self, ScriptError> {
        if payload.len() > MAX_SCRIPT_PAYLOAD_BYTES {
            return Err(ScriptError::PayloadTooLarge {
                bytes: payload.len(),
                limit: MAX_SCRIPT_PAYLOAD_BYTES,
            });
        }
        let envelope: ScriptEnvelope =
            serde_json::from_str(payload).map_err(|_| ScriptError::CorruptPayload {
                reason: "script payload is not valid JSON for the schema",
            })?;
        if envelope.version != SCRIPT_SCHEMA_VERSION {
            return Err(ScriptError::UnsupportedVersion {
                found: envelope.version,
                expected: SCRIPT_SCHEMA_VERSION,
            });
        }
        envelope.script.validate()?;
        Ok(envelope.script)
    }
}

impl fmt::Debug for Script {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Script")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("keyword", &self.keyword)
            .field("program", &self.program)
            .field(
                "args",
                &format_args!("<{} argument(s) redacted>", self.args.len()),
            )
            .field("cwd", &self.cwd)
            .field(
                "env",
                &format_args!("<{} environment entr(ies) redacted>", self.env.len()),
            )
            .field("description", &self.description)
            .finish()
    }
}

#[derive(Serialize)]
struct ScriptEnvelopeRef<'a> {
    version: u32,
    script: &'a Script,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScriptEnvelope {
    version: u32,
    script: Script,
}

fn invalid(field: &'static str, reason: &'static str) -> ScriptError {
    ScriptError::InvalidField { field, reason }
}

fn contains_forbidden_line_break(value: &str) -> bool {
    value.contains('\0') || value.contains('\n') || value.contains('\r')
}

fn validate_bytes(
    field: &'static str,
    value: &str,
    limit: usize,
    allow_empty: bool,
) -> Result<(), ScriptError> {
    if value.is_empty() && !allow_empty {
        return Err(invalid(field, "must not be empty"));
    }
    if value.len() > limit {
        return Err(invalid(field, "exceeds the byte limit"));
    }
    Ok(())
}

fn validate_text(
    field: &'static str,
    value: &str,
    limit: usize,
    allow_empty: bool,
    allow_newlines: bool,
) -> Result<(), ScriptError> {
    if value.is_empty() && !allow_empty {
        return Err(invalid(field, "must not be empty"));
    }
    if value.chars().count() > limit {
        return Err(invalid(field, "exceeds the character limit"));
    }
    if value.contains('\0') {
        return Err(invalid(field, "must not contain NUL"));
    }
    if !allow_newlines && (value.contains('\n') || value.contains('\r')) {
        return Err(invalid(field, "must not contain line breaks"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn script(id: &str) -> Script {
        Script::new(ScriptId::new(id).unwrap(), "Build project", "cargo").unwrap()
    }

    #[test]
    fn script_ids_are_bounded_and_opaque() {
        assert!(ScriptId::new("build.release_1").is_ok());
        assert!(ScriptId::new("").is_err());
        assert!(ScriptId::new("space id").is_err());
        assert!(ScriptId::new("a".repeat(MAX_ID_BYTES + 1)).is_err());
        let id = ScriptId::new("build").unwrap();
        assert_eq!(id.as_str(), "build");
        assert_eq!(id.to_string(), "build");
        assert_eq!(id, ScriptId::from_str("build").unwrap());
    }

    #[test]
    fn validation_rejects_empty_or_unsafe_fields() {
        assert!(Script::new(ScriptId::new("empty").unwrap(), "name", "  ").is_err());
        assert!(Script::new(ScriptId::new("nul").unwrap(), "name", "pro\0gram").is_err());
        assert!(Script::new(ScriptId::new("nl").unwrap(), "name", "pro\ngram").is_err());
        assert!(
            Script::new(
                ScriptId::new("long").unwrap(),
                "n".repeat(MAX_NAME_CHARS + 1),
                "cargo"
            )
            .is_err()
        );

        let mut many = script("many");
        many.args = vec!["a".to_owned(); MAX_ARGS + 1];
        assert!(many.validate().is_err());

        let mut newline_arg = script("arg");
        newline_arg.args = vec!["one\ntwo".to_owned()];
        assert!(newline_arg.validate().is_err());

        let mut env = script("env");
        env.env.insert("A=B".to_owned(), "value".to_owned());
        assert!(env.validate().is_err());
        env.env.clear();
        env.env.insert("A\0B".to_owned(), "value".to_owned());
        assert!(env.validate().is_err());

        let mut keyword = script("keyword");
        keyword.keyword = Some("  ".to_owned());
        assert!(keyword.validate().is_err());

        let mut cwd = script("cwd");
        cwd.cwd = Some(PathBuf::new());
        assert!(cwd.validate().is_err());
    }

    #[test]
    fn validation_accepts_an_empty_argument_and_a_multiline_description() {
        let mut value = script("valid");
        value.args = vec![String::new()];
        value.description = "line one\nline two".to_owned();
        value.keyword = Some("bp".to_owned());
        assert!(value.validate().is_ok());
    }

    #[test]
    fn payload_round_trip_preserves_all_fields() {
        let mut value = script("round-trip");
        value.keyword = Some("bp".to_owned());
        value.args = vec!["build".to_owned(), "--release".to_owned()];
        value.cwd = Some(PathBuf::from("C:/work"));
        value.env.insert("RUST_LOG".to_owned(), "info".to_owned());
        value.description = "Build the workspace".to_owned();

        let payload = value.to_payload_json().unwrap();
        let decoded = Script::from_payload_json(&payload).unwrap();
        assert_eq!(decoded, value);
        assert!(payload.contains("\"version\":1"));
    }

    #[test]
    fn payload_rejects_corrupt_unknown_and_oversized_values() {
        assert!(Script::from_payload_json("not json").is_err());
        assert!(Script::from_payload_json(r#"{"version":2,"script":{}}"#).is_err());
        assert!(Script::from_payload_json(&"x".repeat(MAX_SCRIPT_PAYLOAD_BYTES + 1)).is_err());

        let payload = script("strict").to_payload_json().unwrap();
        let with_unknown = payload.replacen('{', r#"{"unexpected":true,"#, 1);
        assert!(Script::from_payload_json(&with_unknown).is_err());

        let corrupt = script("corrupt")
            .to_payload_json()
            .unwrap()
            .replace("\"program\":\"cargo\"", "\"program\":\"  \"");
        assert!(Script::from_payload_json(&corrupt).is_err());
    }

    #[test]
    fn debug_redacts_arguments_and_environment_values() {
        let mut value = script("debug");
        value.args = vec!["--token".to_owned(), "s3cret-argument".to_owned()];
        value
            .env
            .insert("API_KEY".to_owned(), "s3cret-env".to_owned());
        let debug = format!("{value:?}");
        assert!(!debug.contains("s3cret-argument"));
        assert!(!debug.contains("s3cret-env"));
        assert!(debug.contains("2 argument(s) redacted"));
        assert!(debug.contains("1 environment entr(ies) redacted"));
    }
}
