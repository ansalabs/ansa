//! Text editing and IME-aware input handling.
//!
//! Root text changes invalidate panels, emoji mode and selection details.
//! IME composition remains the gate: navigation and execution must not run
//! while a composition is active.
use crate::*;

pub(crate) fn copy_status(subject: &str) -> String {
    if cfg!(windows) {
        format!("{subject} copied — paste manually")
    } else {
        // GPUI dispatches the native write but returns no completion result.
        format!("Copy requested: {subject} — paste manually")
    }
}

impl Launcher {
    pub(crate) fn on_input_changed(
        &mut self,
        query: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Typing in the root field invalidates any previously prepared menu.
        if self.panel.is_some() {
            self.close_actions(window, cx);
        }
        self.local.clipboard_type_open = false;
        self.local.collection_notice = None;
        let token = self.engine.set_query(query);
        self.refresh_provider_results(token);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.emoji_scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.detail = None;
        self.update_emoji();
        self.update_feature_mode(cx);
        self.warm_image_previews(cx);
        if self.feature_search_input() == &self.collection_input
            && let Some((kind, filter)) = crate::feature_mode::feature_prefix(query)
        {
            self.collection_input.update(cx, |input, cx| {
                input.set_placeholder(
                    if kind == crate::feature_mode::FeatureKind::Snippets {
                        "Search snippets…"
                    } else {
                        "Search script commands…"
                    },
                    cx,
                );
                input.set_value(filter, window, cx);
            });
            self.focus_feature_search(window, cx);
        }
        #[cfg(feature = "upstream-candidate")]
        {
            self.selection_announcement = None;
        }
    }

    /// Ranks the current query through registered providers and applies the
    /// batch for `token`.
    ///
    /// The token must be the one returned by the mutation that invalidated the
    /// previous results, so a stale batch can never overwrite newer state.
    pub(crate) fn refresh_provider_results(&mut self, token: ansa_core::QueryToken) {
        let limit = if self.engine.query().trim().is_empty() {
            self.engine.catalog().len()
        } else {
            self.engine.catalog().len().max(32)
        };
        let results = self
            .registry
            .search_with(self.engine.query(), self.engine.signals(), limit);
        self.engine.apply_batch(
            token,
            results.into_iter().map(|result| result.command).collect(),
        );
    }

    /// Re-ranks through the provider registry after a ranking-signal change.
    ///
    /// Callers that mutate favorites or usage must resync before the next
    /// render, otherwise the engine falls back to its local ranker.
    pub(crate) fn resync_search(&mut self) {
        let token = self.engine.query_token();
        self.refresh_provider_results(token);
    }

    pub(crate) fn is_composing(&self, cx: &App) -> bool {
        #[cfg(windows)]
        if self.local.window_config.editor.is_some() {
            return self
                .form_inputs
                .iter()
                .any(|input| input.read(cx).is_composing());
        }
        self.input.read(cx).is_composing()
            || self.action_input.read(cx).is_composing()
            || (self.feature_search_input() == &self.collection_input
                && self.collection_input.read(cx).is_composing())
            || (self.form_open()
                && self
                    .form_inputs
                    .iter()
                    .any(|input| input.read(cx).is_composing()))
    }

    /// Recomputes the explicit emoji mode from the current query.
    ///
    /// Search is bounded and runs only when the query changes, never on the
    /// render path.
    pub(crate) fn update_emoji(&mut self) {
        self.emoji_query = daily::emoji_mode_query(self.engine.query()).map(str::to_owned);
        self.emoji_selected = 0;
        self.emoji_results.clear();
        self.emoji_error = None;
        let Some(query) = self.emoji_query.as_deref() else {
            return;
        };
        match daily::search_emoji(query, daily::EMOJI_LIMIT) {
            Ok(hits) => self.emoji_results = hits,
            Err(error) => self.emoji_error = Some(error),
        }
    }

    pub(crate) fn copy_emoji(&mut self, cx: &mut Context<Self>) {
        let Some(hit) = self.emoji_results.get(self.emoji_selected) else {
            self.status = "No emoji selected".into();
            cx.notify();
            return;
        };
        cx.write_to_clipboard(ClipboardItem::new_string(hit.grapheme.clone()));
        self.status = if cfg!(windows) {
            format!(
                "Copied {} ({}) — paste manually",
                hit.grapheme, hit.accessible_name
            )
        } else {
            copy_status(&format!("{} ({})", hit.grapheme, hit.accessible_name))
        };
        #[cfg(feature = "upstream-candidate")]
        {
            self.selection_announcement = Some(if cfg!(windows) {
                format!("Copied {}. Paste manually.", hit.accessible_name)
            } else {
                self.status.clone()
            });
        }
        cx.notify();
    }
}
