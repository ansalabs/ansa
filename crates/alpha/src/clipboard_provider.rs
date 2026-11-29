//! Clipboard history search provider and command construction.
//!
//! Clipboard previews are decrypted user content. Commands carry only the
//! bounded preview already produced by `ClipboardService::search`; the full
//! payload is never indexed here.

use ansa_clipboard::ClipboardMatch;
use ansa_domain::{Command, CommandId, CommandKind};

use crate::feature_provider::FeatureCommandProvider;

/// Stable provider name.
pub const CLIPBOARD_PROVIDER_NAME: &str = "clipboard";
/// Provider priority: clipboard rows rank before the application catalog.
///
/// Negative priorities are deliberate (lower runs first): the catalog provider
/// fills the caller's limit, so a positive-priority feature could never surface
/// in the merged launcher results.
pub const CLIPBOARD_PROVIDER_PRIORITY: i32 = -40;
/// Command that opens the clipboard history surface.
pub const CLIPBOARD_MANAGE_COMMAND_ID: &str = "clipboard:manage";
/// Maximum characters used for a row title.
const MAX_TITLE_CHARS: usize = 96;

fn first_line(value: &str, limit: usize) -> String {
    let mut text: String = value
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(limit)
        .collect();
    if text.chars().count() == limit {
        text.push('…');
    }
    text
}

/// Builds the command snapshot from ranked clipboard matches.
pub fn clipboard_commands(matches: &[ClipboardMatch]) -> Vec<Command> {
    let count = matches.len();
    let manage = Command::new(
        CommandId::parse(CLIPBOARD_MANAGE_COMMAND_ID).expect("static clipboard command id"),
        "Clipboard History",
        CommandKind::Feature {
            namespace: "clipboard".into(),
        },
    )
    .with_subtitle(if count == 0 {
        "Copy text to start a sealed history".to_owned()
    } else {
        format!("{count} recent item{}", if count == 1 { "" } else { "s" })
    })
    .with_keywords(["clipboard", "history", "paste"]);

    let mut commands = vec![manage];
    for hit in matches {
        let Ok(id) = CommandId::from_parts("clipboard", hit.item.id.to_string()) else {
            continue;
        };
        let source = hit
            .item
            .source
            .as_ref()
            .map_or("unknown source", ansa_clipboard::SourceApp::name);
        let pinned = if hit.item.pinned { " · pinned" } else { "" };
        commands.push(
            Command::new(
                id,
                first_line(&hit.preview, MAX_TITLE_CHARS),
                CommandKind::Feature {
                    namespace: "clipboard".into(),
                },
            )
            .with_subtitle(format!(
                "{} · {}{}",
                source,
                hit.item.summary.label(),
                pinned
            ))
            .with_keywords([source]),
        );
    }
    commands
}

/// Builds the registered provider from a clipboard search snapshot.
pub fn clipboard_provider(matches: &[ClipboardMatch]) -> FeatureCommandProvider {
    FeatureCommandProvider::new(
        CLIPBOARD_PROVIDER_NAME,
        CLIPBOARD_PROVIDER_PRIORITY,
        clipboard_commands(matches),
    )
}

#[cfg(test)]
mod tests {
    use ansa_clipboard::{ClipboardFormat, ClipboardItem, ItemSummary, SourceConfidence};

    use super::*;

    fn hit(id: u64, preview: &str) -> ClipboardMatch {
        ClipboardMatch {
            item: ClipboardItem {
                id,
                format: ClipboardFormat::Text,
                bytes: preview.len(),
                captured_at: id,
                copy_count: 1,
                first_copied_at: Some(id),
                last_copied_at: Some(id),
                copy_order: 0,
                sequence: id,
                source: None,
                confidence: SourceConfidence::Unknown,
                pinned: false,
                summary: ItemSummary::Text {
                    characters: preview.chars().count(),
                },
            },
            preview: preview.to_owned(),
            score: 10,
        }
    }

    #[test]
    fn commands_expose_the_manager_and_matches() {
        let commands = clipboard_commands(&[hit(7, "alpha\nsecond line")]);
        assert_eq!(commands.len(), 2);
        assert_eq!(commands[0].id.as_str(), CLIPBOARD_MANAGE_COMMAND_ID);
        assert_eq!(commands[1].id.as_str(), "clipboard:7");
        assert_eq!(commands[1].title, "alpha");
        assert!(
            commands[1]
                .subtitle
                .as_deref()
                .unwrap()
                .contains("characters")
        );
    }

    #[test]
    fn an_empty_history_still_exposes_the_manager() {
        assert_eq!(clipboard_commands(&[]).len(), 1);
    }
}
