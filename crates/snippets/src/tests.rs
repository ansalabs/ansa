//! Crate-level tests for the model, library, placeholders and insertion.
//!
//! These tests use injected times and a fake `PasteTarget`; no system clock,
//! clipboard or UI is involved.

use ansa_clipboard::{InsertionConfig, InsertionOutcome, InsertionPolicy, PasteTarget};

use crate::{
    MAX_BODY_BYTES, MAX_EXPANDED_BYTES, MAX_IMPORT_BYTES, MAX_KEYWORD_CHARS, MAX_NAME_CHARS,
    MAX_PAYLOAD_BYTES, MAX_SNIPPETS, MAX_TAG_CHARS, MAX_TAGS, PLACEHOLDER_NAMES,
    PlaceholderContext, SNIPPET_SCHEMA_VERSION, Snippet, SnippetError, SnippetId, SnippetLibrary,
    expand_placeholders, paste_snippet,
};

const ID_HEX: &str = "0123456789abcdef0123456789abcdef";
const OTHER_ID_HEX: &str = "fedcba9876543210fedcba9876543210";

fn sample_id() -> SnippetId {
    SnippetId::parse(ID_HEX).expect("valid fixture id")
}

fn other_id() -> SnippetId {
    SnippetId::parse(OTHER_ID_HEX).expect("valid fixture id")
}

fn snippet() -> Snippet {
    Snippet::new(
        sample_id(),
        "Greeting",
        Some("hi".to_owned()),
        "Hello {date}",
        vec!["email".to_owned()],
        1_700_000_000,
    )
    .expect("valid fixture snippet")
}

fn payload_json(id: &str, keyword: Option<&str>) -> String {
    serde_json::json!({
        "schema_version": SNIPPET_SCHEMA_VERSION,
        "id": id,
        "name": "Payload fixture",
        "keyword": keyword,
        "body": "Body text",
        "tags": ["tag"],
        "created_at": 10,
        "updated_at": 10,
    })
    .to_string()
}

#[test]
fn snippet_normalizes_fields_and_enforces_limits() {
    let snippet = Snippet::new(
        sample_id(),
        "  Greeting  ",
        Some("  Hi ".to_owned()),
        "Hello",
        vec![
            " Work ".to_owned(),
            String::new(),
            "work".to_owned(),
            "Email".to_owned(),
        ],
        10,
    )
    .expect("valid snippet");
    assert_eq!(snippet.name(), "Greeting");
    assert_eq!(snippet.keyword(), Some("Hi"));
    assert_eq!(snippet.tags(), ["Email", "Work"]);
    assert_eq!(snippet.created_at(), 10);
    assert_eq!(snippet.updated_at(), 10);

    let empty_keyword = Snippet::new(
        sample_id(),
        "Name",
        Some("   ".to_owned()),
        "Body",
        Vec::new(),
        1,
    )
    .expect("blank keyword becomes none");
    assert_eq!(empty_keyword.keyword(), None);

    let over_name = "a".repeat(MAX_NAME_CHARS + 1);
    let over_body = "b".repeat(MAX_BODY_BYTES + 1);
    let many_tags: Vec<String> = (0..=MAX_TAGS).map(|index| format!("t{index}")).collect();
    let long_tag = "t".repeat(MAX_TAG_CHARS + 1);
    let long_keyword = "k".repeat(MAX_KEYWORD_CHARS + 1);

    let cases: Vec<(SnippetError, Result<Snippet, SnippetError>)> = vec![
        (
            SnippetError::EmptyName,
            Snippet::new(sample_id(), "   ", None, "Body", Vec::new(), 1),
        ),
        (
            SnippetError::NameTooLong {
                limit: MAX_NAME_CHARS,
            },
            Snippet::new(sample_id(), over_name, None, "Body", Vec::new(), 1),
        ),
        (
            SnippetError::ControlInName,
            Snippet::new(sample_id(), "Bad\nName", None, "Body", Vec::new(), 1),
        ),
        (
            SnippetError::EmptyBody,
            Snippet::new(sample_id(), "Name", None, "  \n ", Vec::new(), 1),
        ),
        (
            SnippetError::BodyTooLong {
                limit: MAX_BODY_BYTES,
            },
            Snippet::new(sample_id(), "Name", None, over_body, Vec::new(), 1),
        ),
        (
            SnippetError::KeywordTooLong {
                limit: MAX_KEYWORD_CHARS,
            },
            Snippet::new(
                sample_id(),
                "Name",
                Some(long_keyword),
                "Body",
                Vec::new(),
                1,
            ),
        ),
        (
            SnippetError::KeywordHasWhitespace,
            Snippet::new(
                sample_id(),
                "Name",
                Some("two words".to_owned()),
                "Body",
                Vec::new(),
                1,
            ),
        ),
        (
            SnippetError::ControlInKeyword,
            Snippet::new(
                sample_id(),
                "Name",
                Some("bad\tkeyword".to_owned()),
                "Body",
                Vec::new(),
                1,
            ),
        ),
        (
            SnippetError::TooManyTags { limit: MAX_TAGS },
            Snippet::new(sample_id(), "Name", None, "Body", many_tags, 1),
        ),
        (
            SnippetError::TagTooLong {
                limit: MAX_TAG_CHARS,
            },
            Snippet::new(sample_id(), "Name", None, "Body", vec![long_tag], 1),
        ),
        (
            SnippetError::ControlInTag,
            Snippet::new(
                sample_id(),
                "Name",
                None,
                "Body",
                vec!["bad\ttag".to_owned()],
                1,
            ),
        ),
    ];
    for (expected, result) in cases {
        assert_eq!(result.expect_err("must be rejected"), expected);
    }
}

#[test]
fn revising_keeps_identity_and_clamps_the_update_time() {
    let original = snippet();
    let revised = original
        .revise(
            "Greeting v2",
            None,
            "Hello again",
            vec!["email".to_owned(), "work".to_owned()],
            1_700_000_100,
        )
        .expect("valid revision");
    assert_eq!(revised.id(), original.id());
    assert_eq!(revised.created_at(), original.created_at());
    assert_eq!(revised.updated_at(), 1_700_000_100);
    assert_eq!(revised.keyword(), None);

    let backwards = original
        .revise("Greeting v3", None, "Body", Vec::new(), 1)
        .expect("valid revision");
    assert_eq!(backwards.updated_at(), original.created_at());
}

#[test]
fn debug_output_never_contains_the_body_or_clipboard_text() {
    let body = "super secret body text";
    let snippet =
        Snippet::new(sample_id(), "Name", None, body, Vec::new(), 1).expect("valid snippet");
    let rendered = format!("{snippet:?}");
    assert!(!rendered.contains(body), "debug output leaked the body");
    assert!(rendered.contains("body_bytes"));

    let context = PlaceholderContext::new(1).with_clipboard_text("clipboard secret");
    let rendered = format!("{context:?}");
    assert!(!rendered.contains("clipboard secret"));
    assert!(rendered.contains("clipboard_bytes"));
}

#[test]
fn payload_round_trip_is_stable() {
    let snippet = snippet();
    let json = snippet.to_payload_json().expect("serialize");
    let loaded = Snippet::from_payload_json(&json).expect("load");
    assert_eq!(loaded, snippet);
    assert_eq!(loaded.to_payload_json().expect("re-serialize"), json);
    assert!(json.contains(&format!(r#""schema_version":{SNIPPET_SCHEMA_VERSION}"#)));

    let local_id = snippet.id().as_str();
    assert_eq!(local_id.len(), 32);
    let record_id = format!("feature.snippet:{local_id}");
    assert!(record_id.len() <= 128);
    assert!(record_id.strip_prefix("feature.snippet:").is_some());
}

#[test]
fn payload_rejects_unknown_fields_versions_and_corruption() {
    let json = snippet().to_payload_json().expect("serialize");

    let unknown_field = format!("{}{}", &json[..json.len() - 1], r#","extra":true}"#);
    assert!(matches!(
        Snippet::from_payload_json(&unknown_field),
        Err(SnippetError::PayloadInvalid { .. })
    ));

    let wrong_version = json.replace(
        &format!(r#""schema_version":{SNIPPET_SCHEMA_VERSION}"#),
        r#""schema_version":2"#,
    );
    assert_eq!(
        Snippet::from_payload_json(&wrong_version).expect_err("version must be rejected"),
        SnippetError::UnsupportedSchemaVersion {
            found: 2,
            supported: SNIPPET_SCHEMA_VERSION,
        }
    );

    assert!(matches!(
        Snippet::from_payload_json("{"),
        Err(SnippetError::PayloadInvalid { .. })
    ));
    assert!(matches!(
        Snippet::from_payload_json("null"),
        Err(SnippetError::PayloadInvalid { .. })
    ));

    let oversized = "x".repeat(MAX_PAYLOAD_BYTES + 1);
    assert_eq!(
        Snippet::from_payload_json(&oversized).expect_err("oversize must be rejected"),
        SnippetError::PayloadTooLarge {
            limit: MAX_PAYLOAD_BYTES
        }
    );
}

#[test]
fn payload_rejects_invalid_identities_fields_and_timestamps() {
    let empty_body = serde_json::json!({
        "schema_version": SNIPPET_SCHEMA_VERSION,
        "id": ID_HEX,
        "name": "Name",
        "keyword": null,
        "body": "   ",
        "tags": [],
        "created_at": 1,
        "updated_at": 1,
    })
    .to_string();
    assert_eq!(
        Snippet::from_payload_json(&empty_body).expect_err("empty body must be rejected"),
        SnippetError::EmptyBody
    );

    let upper_id = empty_body.replace(ID_HEX, "0123456789ABCDEF0123456789ABCDEF");
    assert!(matches!(
        Snippet::from_payload_json(&upper_id),
        Err(SnippetError::InvalidId { .. })
    ));

    let bad_times = empty_body
        .replace(r#""body":"   ""#, r#""body":"Body""#)
        .replace(r#""created_at":1"#, r#""created_at":5"#);
    assert_eq!(
        Snippet::from_payload_json(&bad_times).expect_err("time order must be rejected"),
        SnippetError::InvalidTimestampOrder
    );

    assert!(SnippetId::parse("not-hex").is_err());
    assert!(SnippetId::parse("0123456789abcdef0123456789abcde").is_err());
}

#[test]
fn library_crud_keeps_identities_and_enforces_duplicate_keywords() {
    let mut library = SnippetLibrary::new();
    assert!(library.is_empty());

    let greeting = library
        .create(
            "Greeting",
            Some("hi".to_owned()),
            "Hello",
            vec!["email".to_owned()],
            100,
        )
        .expect("create");
    let notes = library
        .create("Notes", None, "Agenda", Vec::new(), 101)
        .expect("create");

    assert_eq!(library.len(), 2);
    assert_eq!(library.get(greeting.id()), Some(&greeting));
    assert!(library.list().iter().any(|item| item.id() == notes.id()));

    assert_eq!(
        library
            .create("Duplicate", Some("HI".to_owned()), "Body", Vec::new(), 102)
            .expect_err("keyword is case-insensitively unique"),
        SnippetError::DuplicateKeyword {
            keyword: "hi".to_owned()
        }
    );
    assert_eq!(library.len(), 2, "a rejected create must not mutate");

    let updated = library
        .update(
            greeting.id(),
            "Greeting v2",
            Some("hi".to_owned()),
            "Hello again",
            Vec::new(),
            50,
        )
        .expect("update keeps its own keyword");
    assert_eq!(updated.id(), greeting.id());
    assert_eq!(updated.created_at(), 100);
    assert_eq!(updated.updated_at(), 100, "update time is clamped");
    assert_eq!(updated.name(), "Greeting v2");

    assert_eq!(
        library
            .update(
                notes.id(),
                "Notes",
                Some("Hi".to_owned()),
                "Agenda",
                Vec::new(),
                200
            )
            .expect_err("cannot take another snippet's keyword"),
        SnippetError::DuplicateKeyword {
            keyword: "hi".to_owned()
        }
    );

    assert_eq!(
        library
            .update(&sample_id(), "Missing", None, "Body", Vec::new(), 1)
            .expect_err("missing id"),
        SnippetError::NotFound {
            id: ID_HEX.to_owned()
        }
    );

    assert_eq!(
        library.keyword_owner("Hi").map(Snippet::name),
        Some("Greeting v2")
    );
    assert!(library.delete(greeting.id()));
    assert!(!library.delete(greeting.id()));
    assert_eq!(library.len(), 1);

    let mut loaded = Snippet::new(
        other_id(),
        "Loaded",
        Some("loaded".to_owned()),
        "Body",
        Vec::new(),
        1,
    )
    .expect("valid snippet");
    library.insert_loaded(loaded.clone()).expect("insert");
    assert_eq!(
        library.insert_loaded(loaded).expect_err("duplicate id"),
        SnippetError::DuplicateId {
            id: OTHER_ID_HEX.to_owned()
        }
    );
    loaded = Snippet::new(
        sample_id(),
        "Other loaded",
        Some("LOADED".to_owned()),
        "Body",
        Vec::new(),
        1,
    )
    .expect("valid snippet");
    assert_eq!(
        library
            .insert_loaded(loaded)
            .expect_err("duplicate keyword"),
        SnippetError::DuplicateKeyword {
            keyword: "loaded".to_owned()
        }
    );
}

#[test]
fn library_is_bounded() {
    let mut library = SnippetLibrary::new();
    for index in 0..MAX_SNIPPETS {
        library
            .create(
                format!("Snippet {index}"),
                None,
                format!("Body {index}"),
                Vec::new(),
                index as u64,
            )
            .expect("create within the limit");
    }
    assert_eq!(library.len(), MAX_SNIPPETS);
    assert_eq!(
        library
            .create("Overflow", None, "Body", Vec::new(), 0)
            .expect_err("library is full"),
        SnippetError::LibraryFull {
            limit: MAX_SNIPPETS
        }
    );
}

#[test]
fn library_search_is_deterministic_and_bounded() {
    let mut library = SnippetLibrary::new();
    library
        .create(
            "Signature",
            Some("sig".to_owned()),
            "Best regards,\nAda",
            vec!["email".to_owned()],
            100,
        )
        .expect("create");
    library
        .create(
            "Meeting notes",
            Some("meet".to_owned()),
            "Agenda and actions",
            vec!["work".to_owned()],
            101,
        )
        .expect("create");
    library
        .create(
            "Email signature",
            None,
            "Cheers",
            vec!["email".to_owned()],
            102,
        )
        .expect("create");

    let hits = library.search("sig", 10);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].snippet.name(), "Signature");
    assert_eq!(hits[0].score, 1000);

    let hits = library.search("email", 10);
    assert_eq!(
        hits.iter()
            .map(|hit| hit.snippet.name())
            .collect::<Vec<_>>(),
        ["Email signature", "Signature"]
    );

    let hits = library.search("best regards", 10);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].snippet.name(), "Signature");

    assert_eq!(library.search("work", 10).len(), 1);
    assert!(library.search("zzzz", 10).is_empty());
    assert!(library.search("sig", 0).is_empty());
    assert_eq!(library.search("sig", 1).len(), 1);

    let all = library.search("", 10);
    assert_eq!(
        all.iter().map(|hit| hit.snippet.name()).collect::<Vec<_>>(),
        ["Email signature", "Meeting notes", "Signature"]
    );
    assert!(all.iter().all(|hit| hit.score == 0));

    // Equal-score hits order by stable identity.
    let mut ties = SnippetLibrary::new();
    ties.create("Same", None, "one", Vec::new(), 1)
        .expect("create");
    ties.create("Same", None, "two", Vec::new(), 1)
        .expect("create");
    let tie_hits = ties.search("same", 10);
    assert_eq!(tie_hits.len(), 2);
    let ids: Vec<&str> = tie_hits
        .iter()
        .map(|hit| hit.snippet.id().as_str())
        .collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted);

    for name in PLACEHOLDER_NAMES {
        assert!(!name.contains('{'));
    }
}

#[test]
fn library_export_import_round_trip_and_atomic_rejection() {
    let mut library = SnippetLibrary::new();
    library
        .create(
            "Greeting",
            Some("hi".to_owned()),
            "Hello {date}",
            vec!["email".to_owned()],
            100,
        )
        .expect("create");
    library
        .create("Notes", None, "Agenda", Vec::new(), 101)
        .expect("create");

    let exported = library.export_json().expect("export");
    let restored = SnippetLibrary::from_json(&exported).expect("import");
    assert_eq!(restored.len(), library.len());
    let left: Vec<String> = library
        .iter()
        .map(|snippet| snippet.to_payload_json().expect("serialize"))
        .collect();
    let right: Vec<String> = restored
        .iter()
        .map(|snippet| snippet.to_payload_json().expect("serialize"))
        .collect();
    assert_eq!(left, right);

    let mut target = SnippetLibrary::new();
    target
        .create("Existing", None, "Body", Vec::new(), 1)
        .expect("create");
    assert_eq!(target.import_json(&exported).expect("replace"), 2);
    assert_eq!(target.len(), 2);
    assert!(target.iter().all(|snippet| snippet.name() != "Existing"));

    let before: Vec<String> = target
        .iter()
        .map(|snippet| snippet.id().as_str().to_owned())
        .collect();
    let failures = [
        "not json".to_owned(),
        r#"{"schema_version":1,"snippets":[],"extra":true}"#.to_owned(),
        format!(
            r#"{{"schema_version":{},"snippets":[]}}"#,
            SNIPPET_SCHEMA_VERSION + 1
        ),
    ];
    for failure in failures {
        assert!(target.import_json(&failure).is_err());
        let after: Vec<String> = target
            .iter()
            .map(|snippet| snippet.id().as_str().to_owned())
            .collect();
        assert_eq!(before, after, "a rejected import must not mutate");
    }

    let duplicate_keyword = format!(
        r#"{{"schema_version":{SNIPPET_SCHEMA_VERSION},"snippets":[{},{}]}}"#,
        payload_json("00000000000000000000000000000001", Some("dup")),
        payload_json("00000000000000000000000000000002", Some("DUP")),
    );
    assert!(matches!(
        target.import_json(&duplicate_keyword),
        Err(SnippetError::ImportInvalid { .. })
    ));

    let duplicate_id = format!(
        r#"{{"schema_version":{SNIPPET_SCHEMA_VERSION},"snippets":[{},{}]}}"#,
        payload_json("00000000000000000000000000000001", Some("one")),
        payload_json("00000000000000000000000000000001", Some("two")),
    );
    assert!(matches!(
        target.import_json(&duplicate_id),
        Err(SnippetError::ImportInvalid { .. })
    ));

    let oversized = "x".repeat(MAX_IMPORT_BYTES + 1);
    assert_eq!(
        target.import_json(&oversized).expect_err("oversize import"),
        SnippetError::ImportTooLarge {
            limit: MAX_IMPORT_BYTES
        }
    );
    assert_eq!(
        target
            .iter()
            .map(|snippet| snippet.id().as_str().to_owned())
            .collect::<Vec<_>>(),
        before,
        "the library is still unchanged"
    );
}

#[test]
fn explicit_placeholder_set_is_expanded_from_injected_inputs() {
    let context = PlaceholderContext::new(1_700_000_000)
        .with_clipboard_text("pasted text")
        .with_uuid("123e4567-e89b-42d3-a456-426614174000");
    let expanded = expand_placeholders("{date}|{time}|{datetime}|{clipboard}|{uuid}", &context)
        .expect("expand");
    assert_eq!(
        expanded,
        "2023-11-14|22:13:20|2023-11-14 22:13:20|pasted text|123e4567-e89b-42d3-a456-426614174000"
    );
    assert_eq!(context.epoch_seconds(), 1_700_000_000);
    assert_eq!(context.clipboard_text(), Some("pasted text"));
}

#[test]
fn civil_date_conversion_handles_epochs_leap_days_and_the_far_future() {
    let cases = [
        (0_u64, "1970-01-01", "00:00:00"),
        (1, "1970-01-01", "00:00:01"),
        (951_782_400, "2000-02-29", "00:00:00"),
        (951_868_800, "2000-03-01", "00:00:00"),
        (1_582_934_400, "2020-02-29", "00:00:00"),
        (1_582_979_696, "2020-02-29", "12:34:56"),
        (1_709_164_800, "2024-02-29", "00:00:00"),
        (253_402_300_799, "9999-12-31", "23:59:59"),
    ];
    for (epoch, date, time) in cases {
        let context = PlaceholderContext::new(epoch);
        assert_eq!(context.date(), date, "epoch {epoch}");
        assert_eq!(context.time(), time, "epoch {epoch}");
        assert_eq!(
            context.datetime(),
            format!("{date} {time}"),
            "epoch {epoch}"
        );
    }
}

#[test]
fn unknown_and_malformed_placeholders_are_explicit_errors() {
    let context = PlaceholderContext::new(0);

    let unknown = expand_placeholders("Hello {today}", &context).expect_err("unknown");
    assert_eq!(
        unknown,
        SnippetError::UnknownPlaceholder {
            token: "{today}".to_owned()
        }
    );
    assert!(unknown.to_string().contains("{today}"));

    assert_eq!(
        expand_placeholders("{Date}", &context).expect_err("case-sensitive"),
        SnippetError::UnknownPlaceholder {
            token: "{Date}".to_owned()
        }
    );

    for malformed in ["{", "prefix {", "a {b {c} d", "}"] {
        let error = expand_placeholders(malformed, &context).expect_err("malformed");
        assert!(
            matches!(error, SnippetError::MalformedPlaceholder { .. }),
            "unexpected error for {malformed:?}: {error:?}"
        );
    }

    let error = expand_placeholders("{", &context).expect_err("unterminated");
    assert!(error.to_string().contains("malformed"));
}

#[test]
fn escaped_braces_are_literal_and_never_expanded() {
    let context = PlaceholderContext::new(0);
    assert_eq!(
        expand_placeholders("{{date}}", &context).expect("escape"),
        "{date}"
    );
    assert_eq!(expand_placeholders("{{", &context).expect("escape"), "{");
    assert_eq!(expand_placeholders("}}", &context).expect("escape"), "}");
    assert_eq!(
        expand_placeholders("a }} b {{ c", &context).expect("escape"),
        "a } b { c"
    );
    // Escaped clipboard is not substituted, so no clipboard text is required.
    assert_eq!(
        expand_placeholders("{{clipboard}}", &context).expect("escape"),
        "{clipboard}"
    );
}

#[test]
fn clipboard_placeholder_without_text_is_an_error_not_empty_output() {
    let context = PlaceholderContext::new(0);
    assert_eq!(
        expand_placeholders("value={clipboard}", &context).expect_err("no clipboard"),
        SnippetError::ClipboardUnavailable
    );
    let message = SnippetError::ClipboardUnavailable.to_string();
    assert!(message.contains("{clipboard}"));
}

#[test]
fn uuid_fallback_is_deterministic_and_uuid_shaped() {
    let context = PlaceholderContext::new(42);
    let first = context.uuid();
    assert_eq!(first, context.uuid());
    assert_eq!(first.len(), 36);
    let groups: Vec<&str> = first.split('-').collect();
    assert_eq!(
        groups.iter().map(|group| group.len()).collect::<Vec<_>>(),
        [8, 4, 4, 4, 12]
    );
    assert!(
        groups
            .iter()
            .all(|group| group.chars().all(|character| character.is_ascii_hexdigit()))
    );
    assert_eq!(&first[14..15], "4", "version nibble");
    assert!(
        matches!(&first[19..20], "8" | "9" | "a" | "b"),
        "variant nibble: {first}"
    );
    assert_ne!(first, PlaceholderContext::new(43).uuid());

    let supplied = PlaceholderContext::new(0).with_uuid("  supplied-id  ");
    assert_eq!(supplied.uuid(), "supplied-id");
    let blank = PlaceholderContext::new(0).with_uuid("   ");
    assert_eq!(blank.uuid(), PlaceholderContext::new(0).uuid());
}

#[test]
fn expansion_is_bounded() {
    let context =
        PlaceholderContext::new(0).with_clipboard_text("x".repeat(MAX_EXPANDED_BYTES + 1));
    assert_eq!(
        expand_placeholders("{clipboard}", &context).expect_err("too large"),
        SnippetError::ExpansionTooLarge {
            limit: MAX_EXPANDED_BYTES
        }
    );
}

#[derive(Debug)]
struct FakePaste {
    calls: usize,
    text: Option<String>,
    policy: Option<InsertionPolicy>,
    config: Option<InsertionConfig>,
    outcome: InsertionOutcome,
}

impl FakePaste {
    fn new(outcome: InsertionOutcome) -> Self {
        Self {
            calls: 0,
            text: None,
            policy: None,
            config: None,
            outcome,
        }
    }
}

impl PasteTarget for FakePaste {
    fn paste_text(
        &mut self,
        text: &str,
        policy: InsertionPolicy,
        config: InsertionConfig,
    ) -> InsertionOutcome {
        self.calls += 1;
        self.text = Some(text.to_owned());
        self.policy = Some(policy);
        self.config = Some(config);
        self.outcome.clone()
    }
}

fn enabled_config() -> InsertionConfig {
    InsertionConfig {
        automatic_enabled: true,
        allow_focus_request: true,
        allow_input_injection: true,
    }
}

#[test]
fn copy_only_makes_one_expanded_paste_call_and_forwards_arguments() {
    let snippet = snippet();
    let context = PlaceholderContext::new(1_700_000_000);
    let config = enabled_config();
    let mut paste = FakePaste::new(InsertionOutcome::Copied { sequence: 9 });

    let outcome = paste_snippet(
        &mut paste,
        &snippet,
        &context,
        InsertionPolicy::CopyOnly,
        config,
    )
    .expect("copy-only insertion");

    assert_eq!(outcome, InsertionOutcome::Copied { sequence: 9 });
    assert!(outcome.copied());
    assert_eq!(paste.calls, 1);
    assert_eq!(paste.text.as_deref(), Some("Hello 2023-11-14"));
    assert_eq!(paste.policy, Some(InsertionPolicy::CopyOnly));
    assert_eq!(paste.config, Some(config));
}

#[test]
fn automatic_outcomes_are_reported_truthfully() {
    let snippet = snippet();
    let context = PlaceholderContext::new(0);

    let cases = [
        (InsertionOutcome::Inserted { sequence: 3 }, true, "inserted"),
        (
            InsertionOutcome::Unverified {
                reason: "no evidence".to_owned(),
                sequence: 3,
            },
            false,
            "unverified",
        ),
        (
            InsertionOutcome::CopyFallback {
                reason: "focus denied".to_owned(),
                sequence: 3,
            },
            false,
            "copy-fallback",
        ),
        (
            InsertionOutcome::Denied {
                reason: "permission".to_owned(),
                copied: true,
            },
            false,
            "denied",
        ),
    ];
    for (expected, inserted, label) in cases {
        let mut paste = FakePaste::new(expected.clone());
        let outcome = paste_snippet(
            &mut paste,
            &snippet,
            &context,
            InsertionPolicy::Automatic,
            enabled_config(),
        )
        .expect("insertion");
        assert_eq!(paste.calls, 1);
        assert_eq!(outcome, expected);
        assert_eq!(outcome.claims_inserted(), inserted);
        assert_eq!(outcome.label(), label);
        assert_eq!(paste.policy, Some(InsertionPolicy::Automatic));
    }
}

#[test]
fn a_placeholder_error_means_no_paste_attempt() {
    let context = PlaceholderContext::new(0);

    let unknown = Snippet::new(sample_id(), "Unknown", None, "Hello {today}", Vec::new(), 1)
        .expect("valid snippet");
    let mut paste = FakePaste::new(InsertionOutcome::Copied { sequence: 1 });
    assert!(matches!(
        paste_snippet(
            &mut paste,
            &unknown,
            &context,
            InsertionPolicy::CopyOnly,
            InsertionConfig::default()
        ),
        Err(SnippetError::UnknownPlaceholder { .. })
    ));
    assert_eq!(paste.calls, 0);

    let clipboard = Snippet::new(sample_id(), "Clipboard", None, "{clipboard}", Vec::new(), 1)
        .expect("valid snippet");
    assert_eq!(
        paste_snippet(
            &mut paste,
            &clipboard,
            &context,
            InsertionPolicy::CopyOnly,
            InsertionConfig::default()
        )
        .expect_err("no clipboard text"),
        SnippetError::ClipboardUnavailable
    );
    assert_eq!(paste.calls, 0);

    let oversized =
        PlaceholderContext::new(0).with_clipboard_text("x".repeat(MAX_EXPANDED_BYTES + 1));
    assert_eq!(
        paste_snippet(
            &mut paste,
            &clipboard,
            &oversized,
            InsertionPolicy::CopyOnly,
            InsertionConfig::default()
        )
        .expect_err("oversized expansion"),
        SnippetError::ExpansionTooLarge {
            limit: MAX_EXPANDED_BYTES
        }
    );
    assert_eq!(paste.calls, 0);
}
