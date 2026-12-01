//! Debug-only synthetic widget/action routing checks, not physical key or IME tests.
use super::*;
use ansa_onboarding::Step;
use gpui::EntityInputHandler;

fn replace(input: &Entity<TextInput>, text: &str, window: &mut Window, cx: &mut App) {
    input.update(cx, |input, cx| {
        let length = input.text().encode_utf16().count();
        input.replace_text_in_range(Some(0..length), text, window, cx);
    });
}

fn key(source: &'static str, window: &mut Window, cx: &mut App) {
    window.dispatch_keystroke(
        gpui::Keystroke::parse(source).expect("fixture keystroke"),
        cx,
    );
}

pub(super) fn start(view: Entity<Launcher>, window: &mut Window) {
    window.on_next_frame(move |window, cx| step(view, 0, None, window, cx));
}

fn step(
    view: Entity<Launcher>,
    stage: u8,
    mut appearance_bounds: Option<Bounds<gpui::Pixels>>,
    window: &mut Window,
    cx: &mut App,
) {
    if (26..=29).contains(&stage) {
        assert_eq!(
            Some(window.bounds()),
            appearance_bounds,
            "appearance toggles must not move or resize the launcher"
        );
    }
    match stage {
        0 => {
            let families = cx.text_system().all_font_names();
            for expected in [visual::SANS, visual::MONO, visual::SERIF] {
                assert!(
                    families.iter().any(|family| family == expected),
                    "bundled font family {expected} was not registered"
                );
            }
            key("ctrl-k", window, cx);
        }
        1 => {
            let this = view.read(cx);
            assert!(this.panel.is_some(), "Ctrl+K action must open the panel");
            assert!(this.action_input.focus_handle(cx).is_focused(window));
            let input = this.action_input.clone();
            replace(&input, "pin", window, cx);
        }
        2 => {
            let this = view.read(cx);
            let panel = this
                .panel
                .as_ref()
                .expect("panel must stay open while filtering");
            assert_eq!(panel.visible_entries().len(), 1);
            assert_eq!(panel.selected().unwrap().id, ActionId::ToggleFavorite);
            assert_eq!(
                this.engine.query(),
                "",
                "action query must not change root query"
            );
            key("down", window, cx);
            key("enter", window, cx);
        }
        3 => {
            let this = view.read(cx);
            assert!(this.panel.is_none());
            assert!(
                this.engine
                    .signals()
                    .is_favorite(&this.engine.selected().unwrap().id)
            );
            assert!(this.input.focus_handle(cx).is_focused(window));
            let input = this.input.clone();
            replace(&input, "1/0", window, cx);
        }
        4 => {
            assert!(matches!(
                route_query(view.read(cx).engine.query()),
                QueryRoute::Calculator(Err(_))
            ));
            window.dispatch_action(Box::new(Execute), cx);
        }
        5 => {
            let this = view.read(cx);
            assert!(this.status.contains("division by zero"));
            assert!(
                this.detail.is_none(),
                "invalid arithmetic must not execute a command"
            );
            let input = this.input.clone();
            replace(&input, "", window, cx);
        }
        6 => window.dispatch_action(Box::new(Actions), cx),
        7 => {
            let input = view.read(cx).action_input.clone();
            replace(&input, "zz-no-such-action", window, cx);
        }
        8 => {
            assert!(view.read(cx).panel.as_ref().unwrap().selected().is_none());
            window.dispatch_action(Box::new(Execute), cx);
        }
        9 => {
            assert!(
                view.read(cx).panel.is_some(),
                "Enter with no actions must be a no-op"
            );
            key("escape", window, cx);
        }
        10 => {
            let this = view.read(cx);
            assert!(this.panel.is_none());
            assert!(this.input.focus_handle(cx).is_focused(window));
            assert_eq!(this.action_input.read(cx).text(), "");
            key("tab", window, cx);
        }
        11 => {
            assert!(
                view.read(cx).actions_focus.is_focused(window),
                "Tab must reach the footer control"
            );
            key("enter", window, cx);
        }
        12 => {
            assert!(
                view.read(cx).panel.is_some(),
                "Enter on footer must reopen actions"
            );
            key("tab", window, cx);
        }
        13 => {
            assert!(view.read(cx).panel.is_none());
            assert!(view.read(cx).actions_focus.is_focused(window));
            key("shift-tab", window, cx);
        }
        14 => {
            assert!(view.read(cx).input.focus_handle(cx).is_focused(window));
            window.dispatch_action(Box::new(Actions), cx);
        }
        15 => {
            assert!(view.read(cx).panel.is_some());
            view.update(cx, |this, cx| {
                this.replace_catalog(vec![]);
                cx.notify();
            });
        }
        16 => {
            let this = view.read(cx);
            assert!(
                this.panel.is_some(),
                "invalidated menu must not silently expose root Enter"
            );
            assert!(
                !this
                    .panel
                    .as_ref()
                    .unwrap()
                    .target()
                    .is_current(&this.engine)
            );
            window.dispatch_action(Box::new(Execute), cx);
        }
        17 => {
            let this = view.read(cx);
            assert!(this.panel.is_none());
            assert!(this.detail.is_none());
            assert!(this.status.contains("target changed"));
            let input = this.input.clone();
            replace(&input, &"😀".repeat(4097), window, cx);
        }
        18 => {
            let this = view.read(cx);
            assert!(this.status.starts_with("Input not changed:"));
            assert_eq!(this.input.read(cx).text(), "");
            assert_eq!(this.engine.query(), "");
            let input = this.input.clone();
            replace(&input, "undo-check", window, cx);
        }
        19 => {
            assert_eq!(view.read(cx).engine.query(), "undo-check");
            window.dispatch_keystroke(
                gpui::Keystroke::parse(if cfg!(target_os = "macos") {
                    "cmd-z"
                } else {
                    "ctrl-z"
                })
                .unwrap(),
                cx,
            );
        }
        20 => {
            assert_eq!(view.read(cx).engine.query(), "");
            window.dispatch_keystroke(
                gpui::Keystroke::parse(if cfg!(target_os = "macos") {
                    "cmd-shift-z"
                } else {
                    "ctrl-y"
                })
                .unwrap(),
                cx,
            );
        }
        21 => {
            let this = view.read(cx);
            assert_eq!(this.engine.query(), "undo-check");
            let input = this.input.clone();
            input.update(cx, |input, cx| {
                input.replace_and_mark_text_in_range(
                    Some(0..input.text().encode_utf16().count()),
                    "漢",
                    Some(1..1),
                    window,
                    cx,
                );
            });
        }
        22 => {
            assert!(view.read(cx).input.read(cx).is_composing());
            window.dispatch_keystroke(
                gpui::Keystroke::parse(if cfg!(target_os = "macos") {
                    "cmd-z"
                } else {
                    "ctrl-z"
                })
                .unwrap(),
                cx,
            );
        }
        23 => {
            let input = view.read(cx).input.clone();
            assert_eq!(input.read(cx).text(), "漢");
            assert!(
                input.read(cx).is_composing(),
                "undo must not interrupt marked text"
            );
            input.update(cx, |input, cx| input.unmark_text(window, cx));
        }
        24 => {
            window.dispatch_keystroke(
                gpui::Keystroke::parse(if cfg!(target_os = "macos") {
                    "cmd-z"
                } else {
                    "ctrl-z"
                })
                .unwrap(),
                cx,
            );
        }
        25 => {
            let this = view.read(cx);
            assert_eq!(this.engine.query(), "undo-check");
            assert!(!this.input.read(cx).is_composing());
            appearance_bounds = Some(window.bounds());
            key("ctrl-shift-g", window, cx);
        }
        26 => {
            let expected = std::env::args().any(|arg| arg == "--opaque");
            let this = view.read(cx);
            assert_eq!(this.glass, expected && this.appearance_notice.is_none());
            assert_eq!(view.read(cx).engine.query(), "undo-check");
            assert!(view.read(cx).input.focus_handle(cx).is_focused(window));
            key("ctrl-shift-g", window, cx);
        }
        27 => {
            let this = view.read(cx);
            assert_eq!(
                this.glass,
                !std::env::args().any(|arg| arg == "--opaque") && this.appearance_notice.is_none()
            );
            #[cfg(target_os = "windows")]
            if let Some(reason) = &this.appearance_notice {
                assert!(this.backdrop.is_none());
                assert!(
                    !std::env::args().any(|arg| arg == "--require-frost"),
                    "Native frosted backdrop unavailable: {reason}"
                );
                println!("Ansa appearance smoke: opaque fallback ({reason})");
            } else {
                assert!(
                    this.backdrop.is_some(),
                    "both toggles must retain the native backdrop"
                );
                println!("Ansa appearance smoke: native backdrop attached and toggled");
            }
            #[cfg(target_os = "linux")]
            println!("Ansa appearance smoke: Wayland blur request or X11 opaque fallback checked");
            #[cfg(target_os = "macos")]
            println!(
                "Ansa appearance smoke: GPUI request or opaque fallback checked; actual vibrancy not verified"
            );
            key("ctrl-shift-t", window, cx);
        }
        28 => {
            assert_eq!(
                view.read(cx).light,
                !std::env::args().any(|arg| arg == "--light")
            );
            assert_eq!(view.read(cx).engine.query(), "undo-check");
            assert!(view.read(cx).input.focus_handle(cx).is_focused(window));
            key("ctrl-shift-t", window, cx);
        }
        29 => {
            assert_eq!(
                view.read(cx).light,
                std::env::args().any(|arg| arg == "--light")
            );
            let input = view.read(cx).input.clone();
            replace(&input, "emoji smile", window, cx);
        }
        30 => {
            let this = view.read(cx);
            assert_eq!(this.emoji_query.as_deref(), Some("smile"));
            assert!(!this.emoji_results.is_empty());
            assert!(this.emoji_results.len() <= daily::EMOJI_LIMIT);
            assert_eq!(this.emoji_selected, 0);
            assert!(this.emoji_error.is_none());
            key("down", window, cx);
        }
        31 => {
            let this = view.read(cx);
            let expected = 1.min(this.emoji_results.len().saturating_sub(1));
            assert_eq!(this.emoji_selected, expected);
            assert_eq!(this.engine.query(), "emoji smile");
            let input = this.input.clone();
            replace(&input, "", window, cx);
        }
        32 => {
            let this = view.read(cx);
            assert!(this.emoji_query.is_none());
            assert!(this.emoji_results.is_empty());
            assert!(
                daily::builtin_commands()
                    .iter()
                    .any(|command| command.id.as_str() == daily::SETUP_COMMAND_ID),
                "Start Setup must be available without opening storage"
            );
            view.update(cx, |this, cx| {
                this.replace_catalog(daily::builtin_commands());
                let index = this
                    .engine
                    .catalog()
                    .iter()
                    .position(|command| command.id.as_str() == daily::SETUP_COMMAND_ID)
                    .expect("Start Setup in fixture catalog");
                this.engine.select_index(index);
                cx.notify();
            });
            window.dispatch_action(Box::new(Execute), cx);
        }
        33 => {
            let this = view.read(cx);
            let setup = this.setup.as_ref().expect("setup fixture must open");
            assert_eq!(setup.onboarding().step(), Step::Welcome);
            assert_eq!(setup.focused(), Some(daily::SetupControl::Continue));
            assert!(this.setup_focus.is_focused(window));
            key("space", window, cx);
        }
        34 => {
            let this = view.read(cx);
            let setup = this.setup.as_ref().expect("setup must stay open");
            assert_eq!(setup.onboarding().step(), Step::Shortcut);
            assert_eq!(setup.focused(), Some(daily::SetupControl::Continue));
            key("tab", window, cx);
            key("tab", window, cx);
            let setup = view.read(cx).setup.as_ref().expect("setup");
            assert_eq!(setup.focused(), Some(daily::SetupControl::Skip));
            key("enter", window, cx);
        }
        35 => {
            let this = view.read(cx);
            let setup = this.setup.as_ref().expect("setup");
            assert_eq!(setup.onboarding().step(), Step::TryLaunch);
            assert!(
                setup
                    .onboarding()
                    .warning_for(Step::Shortcut)
                    .is_some_and(|warning| warning.contains("Shortcut setup was skipped"))
            );
            assert_eq!(setup.focused(), Some(daily::SetupControl::Continue));
            key("tab", window, cx);
            let setup = view.read(cx).setup.as_ref().expect("setup");
            assert_eq!(setup.focused(), Some(daily::SetupControl::TestLaunch));
            key("tab", window, cx);
            let setup = view.read(cx).setup.as_ref().expect("setup");
            assert_eq!(setup.focused(), Some(daily::SetupControl::Skip));
            key("space", window, cx);
        }
        36 => {
            let this = view.read(cx);
            let setup = this.setup.as_ref().expect("setup");
            assert_eq!(setup.onboarding().step(), Step::Integrations);
            assert!(
                setup
                    .onboarding()
                    .warning_for(Step::TryLaunch)
                    .is_some_and(|warning| warning.contains("No successful application launch"))
            );
            assert_eq!(setup.focused(), Some(daily::SetupControl::Continue));
            key("enter", window, cx);
        }
        37 => {
            let this = view.read(cx);
            let setup = this.setup.as_ref().expect("setup");
            assert_eq!(setup.onboarding().step(), Step::Done);
            assert!(!setup.onboarding().status().is_completed());
            assert_eq!(setup.focused(), Some(daily::SetupControl::Finish));
            key("enter", window, cx);
        }
        38 => {
            let this = view.read(cx);
            let setup = this.setup.as_ref().expect("setup");
            assert!(setup.onboarding().status().is_completed());
            assert_eq!(setup.focused(), Some(daily::SetupControl::Reset));
            key("enter", window, cx);
            let setup = view.read(cx).setup.as_ref().expect("setup");
            assert_eq!(setup.onboarding().step(), Step::Welcome);
        }
        39 => {
            assert!(view.read(cx).setup.is_some());
            key("escape", window, cx);
            let this = view.read(cx);
            assert!(this.setup.is_none());
            assert!(this.input.focus_handle(cx).is_focused(window));
        }
        40 => {
            // Keyboard journey starts at the empty-query browse list. The
            // fixture catalog was restored by the setup stages.
            let this = view.read(cx);
            assert_eq!(this.engine.query(), "");
            assert!(
                this.engine.results().len() >= 2,
                "the keyboard journey needs at least two results"
            );
            key("alt-end", window, cx);
            let this = view.read(cx);
            let last = this.engine.results().len() - 1;
            assert_eq!(
                this.engine.selected_index(),
                Some(last),
                "Alt+End must select the last result"
            );
            assert!(
                this.input.focus_handle(cx).is_focused(window),
                "First/Last navigation must not move focus out of the query field"
            );
        }
        41 => {
            key("alt-home", window, cx);
            let this = view.read(cx);
            assert_eq!(
                this.engine.selected_index(),
                Some(0),
                "Alt+Home must select the first result"
            );
        }
        42 => {
            key("ctrl-n", window, cx);
            assert_eq!(
                view.read(cx).engine.selected_index(),
                Some(1),
                "Ctrl+N must move down one result"
            );
            key("ctrl-p", window, cx);
            assert_eq!(
                view.read(cx).engine.selected_index(),
                Some(0),
                "Ctrl+P must move up one result"
            );
        }
        43 => {
            key("ctrl-k", window, cx);
            let this = view.read(cx);
            let panel = this
                .panel
                .as_ref()
                .expect("Ctrl+K must open the action panel from the keyboard");
            assert!(this.action_input.focus_handle(cx).is_focused(window));
            assert!(panel.visible_entries().len() >= 2);
            let last = panel.visible_entries().len() - 1;
            key("alt-end", window, cx);
            let panel = view.read(cx).panel.as_ref().expect("panel stays open");
            assert_eq!(
                panel.selected_index(),
                Some(last),
                "Alt+End must select the last visible action"
            );
        }
        44 => {
            key("alt-home", window, cx);
            let panel = view.read(cx).panel.as_ref().expect("panel stays open");
            assert_eq!(
                panel.selected_index(),
                Some(0),
                "Alt+Home must select the first visible action"
            );
            key("escape", window, cx);
            let this = view.read(cx);
            assert!(this.panel.is_none(), "Escape must close the panel");
            assert!(
                this.input.focus_handle(cx).is_focused(window),
                "closing actions must return focus to the query field"
            );
        }
        45 => {
            let input = view.read(cx).input.clone();
            replace(&input, "clipboard", window, cx);
        }
        46 => {
            let this = view.read(cx);
            assert_eq!(
                this.local
                    .mode
                    .as_ref()
                    .map(crate::feature_mode::FeatureMode::kind),
                Some(crate::feature_mode::FeatureKind::Clipboard)
            );
            let input = this.input.clone();
            replace(&input, "snippets", window, cx);
        }
        47 => {
            let this = view.read(cx);
            assert_eq!(
                this.local
                    .mode
                    .as_ref()
                    .map(crate::feature_mode::FeatureMode::kind),
                Some(crate::feature_mode::FeatureKind::Snippets)
            );
            let input = this.input.clone();
            replace(&input, "scripts", window, cx);
        }
        48 => {
            let this = view.read(cx);
            assert_eq!(
                this.local
                    .mode
                    .as_ref()
                    .map(crate::feature_mode::FeatureMode::kind),
                Some(crate::feature_mode::FeatureKind::Scripts)
            );
            let input = this.input.clone();
            replace(&input, "windows", window, cx);
        }
        49 => {
            let this = view.read(cx);
            assert_eq!(
                this.local
                    .mode
                    .as_ref()
                    .map(crate::feature_mode::FeatureMode::kind),
                Some(crate::feature_mode::FeatureKind::Windows)
            );
            assert!(!this.local.mode.as_ref().unwrap().status().is_empty());
            let input = this.input.clone();
            replace(&input, "snippets", window, cx);
        }
        50 => {
            view.update(cx, |this, cx| {
                if let Some(crate::feature_mode::FeatureMode::Snippets(mode)) =
                    this.local.mode.as_mut()
                {
                    mode.refresh(vec![crate::views::snippets::SnippetRow::new(
                        "00000000000000000000000000000001",
                        "Smoke greeting",
                        Some("hi".into()),
                        Vec::new(),
                        "Hello {date}",
                    )]);
                }
                cx.notify();
            });
            let this = view.read(cx);
            let rows = this.local.mode.as_ref().unwrap().rows();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].title, "Smoke greeting");
            let input = this.input.clone();
            replace(&input, "snippets hello", window, cx);
        }
        51 => {
            let this = view.read(cx);
            assert!(this.collection_input.focus_handle(cx).is_focused(window));
            key("ctrl-k", window, cx);
        }
        52 => {
            let this = view.read(cx);
            assert!(this.feature_menu_open());
            assert!(this.action_input.focus_handle(cx).is_focused(window));
            let input = this.action_input.clone();
            replace(&input, "edit snippet", window, cx);
        }
        53 => {
            let this = view.read(cx);
            assert_eq!(this.snippet_menu_items().len(), 1);
            key("enter", window, cx);
        }
        54 => {
            let this = view.read(cx);
            assert!(this.form_open());
            assert!(this.form_inputs[3].focus_handle(cx).is_focused(window));
            key("tab", window, cx);
            let this = view.read(cx);
            assert!(this.form_inputs[0].focus_handle(cx).is_focused(window));
            key("shift-tab", window, cx);
        }
        55 => {
            let this = view.read(cx);
            assert!(this.form_inputs[3].focus_handle(cx).is_focused(window));
            let body = this.form_inputs[3].clone();
            let long = format!(
                "{}{}",
                "Line of text\n".repeat(40),
                r"Last line with a literal \n"
            );
            replace(&body, &long, window, cx);
            key("enter", window, cx);
            assert_eq!(body.read(cx).text(), format!("{long}\n"));
            assert!(
                view.read(cx).form_open(),
                "Enter in the body must leave the form open"
            );
        }
        56 => {
            key("ctrl-enter", window, cx);
        }
        57 => {
            let this = view.read(cx);
            let form = this
                .local
                .form
                .as_ref()
                .expect("storage-free fixture cannot save");
            assert!(form.error.is_some(), "Ctrl+Enter must submit the form");
            let body = this.form_inputs[3].clone();
            replace(&body, "Hello {date}", window, cx);
        }
        58 => {
            key("escape", window, cx);
        }
        59 => {
            let this = view.read(cx);
            assert!(!this.form_open());
            assert!(this.collection_input.focus_handle(cx).is_focused(window));
            key("escape", window, cx);
        }
        60 => {
            let this = view.read(cx);
            assert!(
                this.local.mode.is_none(),
                "Escape must leave the feature mode and clear the query"
            );
            let input = this.input.clone();
            replace(&input, "snippets", window, cx);
        }
        61 => {
            key("enter", window, cx);
        }
        62 => {
            let this = view.read(cx);
            assert!(this.form_open());
            assert!(this.form_inputs[3].focus_handle(cx).is_focused(window));
            key("ctrl-k", window, cx);
        }
        63 => {
            let this = view.read(cx);
            assert_eq!(this.local.form.as_ref().unwrap().placeholder, Some(0));
            key("down", window, cx);
            key("enter", window, cx);
        }
        64 => {
            let this = view.read(cx);
            let body = this.form_inputs[3].clone();
            assert_eq!(body.read(cx).text(), "{time}");
            replace(&body, "", window, cx);
            key("shift-tab", window, cx);
            let tags = view.read(cx).form_inputs[2].clone();
            assert!(tags.focus_handle(cx).is_focused(window));
            replace(&tags, "replies", window, cx);
        }
        65 => {
            key("enter", window, cx);
            assert_eq!(view.read(cx).local.form.as_ref().unwrap().tags, ["replies"]);
            key("ctrl-backspace", window, cx);
            assert!(view.read(cx).local.form.as_ref().unwrap().tags.is_empty());
        }
        66 => {
            key("escape", window, cx);
            let this = view.read(cx);
            assert!(!this.form_open());
            let input = this.input.clone();
            replace(&input, "scripts", window, cx);
        }
        67 => {
            key("enter", window, cx);
        }
        68 => {
            let this = view.read(cx);
            assert!(this.form_inputs[2].focus_handle(cx).is_focused(window));
            key("ctrl-enter", window, cx);
        }
        69 => {
            let this = view.read(cx);
            assert_eq!(this.local.form.as_ref().unwrap().error_field, Some(0));
            let name = this.form_inputs[0].clone();
            let program = this.form_inputs[2].clone();
            let arguments = this.form_inputs[3].clone();
            replace(&name, "Show notes", window, cx);
            replace(&program, "notepad.exe", window, cx);
            replace(&arguments, r#""C:\Notes\Today notes.txt""#, window, cx);
        }
        70 => {
            let this = view.read(cx);
            let form = this.local.form.as_ref().unwrap();
            assert!(form.error.is_none());
            assert_eq!(
                crate::feature_mode::split_arguments(&form.values[3]).unwrap(),
                [r"C:\Notes\Today notes.txt"]
            );
            let inputs = [0, 2, 3].map(|index| this.form_inputs[index].clone());
            for input in inputs {
                replace(&input, "", window, cx);
            }
        }
        71 => {
            key("escape", window, cx);
            let this = view.read(cx);
            assert!(!this.form_open());
            key("escape", window, cx);
        }
        72 => {
            let this = view.read(cx);
            assert!(this.local.mode.is_none());
            let input = this.input.clone();
            replace(&input, "scripts", window, cx);
        }
        73 => {
            view.update(cx, |this, cx| {
                if let Some(crate::feature_mode::FeatureMode::Scripts(mode)) =
                    this.local.mode.as_mut()
                {
                    let mut row = crate::views::scripts::ScriptRow::new(
                        "show-notes",
                        "Show notes",
                        "notepad.exe",
                    );
                    row.args = vec![r"C:\Notes\Today notes.txt".into()];
                    row.cwd = Some(r"C:\Notes".into());
                    row.description = "Open today’s local notes.".into();
                    mode.replace_rows(vec![row]);
                }
                cx.notify();
            });
        }
        74 => {
            let input = view.read(cx).collection_input.clone();
            replace(&input, "no such command", window, cx);
        }
        75 => {
            let this = view.read(cx);
            assert!(this.local.mode.as_ref().unwrap().rows().is_empty());
            let input = this.collection_input.clone();
            replace(&input, "show notes", window, cx);
        }
        76 => {
            key("ctrl-k", window, cx);
        }
        77 => {
            let input = view.read(cx).action_input.clone();
            replace(&input, "edit script", window, cx);
        }
        78 => {
            key("enter", window, cx);
        }
        79 => {
            let this = view.read(cx);
            let form = this.local.form.as_ref().unwrap();
            assert_eq!(form.title(), "Edit Script");
            assert_eq!(form.values[4], r"C:\Notes");
            assert_eq!(
                crate::feature_mode::split_arguments(&form.values[3]).unwrap(),
                [r"C:\Notes\Today notes.txt"]
            );
            key("escape", window, cx);
        }
        80 => {
            key("escape", window, cx);
            let input = view.read(cx).input.clone();
            replace(&input, "integration", window, cx);
        }
        81 => {
            let this = view.read(cx);
            assert_eq!(this.engine.query(), "integration");
            let results = this.engine.results();
            assert!(
                !results.is_empty(),
                "provider search must return the Settings builtin"
            );
            assert_eq!(
                results[0].id.as_str(),
                "ansa:settings",
                "the first provider result for 'integration' must be the Settings builtin"
            );
            assert_eq!(
                this.engine.selected_index(),
                Some(0),
                "a provider batch must preserve a stable first selection"
            );
            assert_eq!(
                this.engine.selected().map(|command| command.id.as_str()),
                Some("ansa:settings")
            );
            // The engine must hold exactly the registry's provider path, not a
            // locally re-ranked list.
            let provider: Vec<String> = this
                .registry
                .search_with(
                    this.engine.query(),
                    this.engine.signals(),
                    this.engine.catalog().len(),
                )
                .into_iter()
                .map(|result| result.command.id.as_str().to_owned())
                .collect();
            let engine: Vec<String> = results
                .iter()
                .map(|command| command.id.as_str().to_owned())
                .collect();
            assert_eq!(
                provider, engine,
                "typed results must come from the provider registry"
            );
            assert!(
                this.input.focus_handle(cx).is_focused(window),
                "search results must keep focus in the query field"
            );
            let input = this.input.clone();
            view.update(cx, semantic_search_fixture);
            replace(&input, "snipp", window, cx);
        }
        82 => {
            let this = view.read(cx);
            let selected = this.engine.selected().unwrap();
            assert_eq!(selected.id.as_str(), ansa_alpha::SNIPPET_MANAGE_COMMAND_ID);
            assert_eq!(
                result_presentation::command(selected).primary,
                Some("Open Snippets")
            );
            let input = this.input.clone();
            replace(&input, "scrit", window, cx);
        }
        83 => {
            let this = view.read(cx);
            let selected = this.engine.selected().unwrap();
            assert_eq!(selected.id.as_str(), ansa_alpha::SCRIPT_MANAGE_COMMAND_ID);
            assert_eq!(
                result_presentation::command(selected).primary,
                Some("Open Scripts")
            );
            let input = this.input.clone();
            replace(&input, "demo", window, cx);
        }
        84 => {
            let this = view.read(cx);
            let results = this.engine.results();
            assert!(
                results
                    .iter()
                    .any(|result| result.search_role == ansa_domain::SearchRole::ClipboardImage)
            );
            assert!(
                results
                    .iter()
                    .any(|result| matches!(result.kind, CommandKind::Application { .. }))
            );
            #[cfg(windows)]
            replace(&this.input.clone(), "Left Half", window, cx);
            #[cfg(not(windows))]
            {
                finish(window, cx, view, 85);
                return;
            }
        }
        #[cfg(windows)]
        85 => {
            let this = view.read(cx);
            assert!(this.local.mode.is_none());
            let command = this.engine.selected().unwrap();
            assert_eq!(command.id.as_str(), "window:left-half");
            assert_eq!(
                result_presentation::command(command).primary,
                Some("Apply Layout")
            );
            replace(&this.input.clone(), "window management", window, cx);
        }
        #[cfg(windows)]
        86 => {
            let this = view.read(cx);
            assert!(
                matches!(&this.local.mode, Some(crate::feature_mode::FeatureMode::Windows(mode)) if mode.catalog && mode.rows().len() > 40)
            );
            replace(&this.input.clone(), "Switch Windows", window, cx);
        }
        #[cfg(windows)]
        87 => {
            assert_eq!(
                view.read(cx).engine.selected().unwrap().id.as_str(),
                ansa_alpha::WINDOW_MANAGE_COMMAND_ID
            );
            key("enter", window, cx);
        }
        #[cfg(windows)]
        88 => {
            use ansa_platform_api::window::{WindowBounds, WindowInfo, WindowState};
            view.update(cx, |this, cx| {
                let Some(crate::feature_mode::FeatureMode::Windows(mode)) =
                    this.local.mode.as_mut()
                else {
                    panic!("switch windows did not open")
                };
                assert!(!mode.catalog);
                let exe = std::env::var_os("WINDIR")
                    .map(PathBuf::from)
                    .unwrap()
                    .join("System32/notepad.exe")
                    .to_string_lossy()
                    .into_owned();
                mode.replace_fixture([
                    (
                        WindowInfo::new(
                            10,
                            "Meeting notes — Notepad",
                            "Notepad",
                            0,
                            WindowBounds::new(0, 0, 640, 480),
                            true,
                            Some(0),
                            WindowState::Normal,
                        ),
                        Some(exe),
                    ),
                    (
                        WindowInfo::new(
                            11,
                            "Documents — File Explorer",
                            "File Explorer",
                            0,
                            WindowBounds::new(0, 0, 800, 600),
                            false,
                            Some(0),
                            WindowState::Maximized,
                        ),
                        std::env::var_os("WINDIR")
                            .map(PathBuf::from)
                            .map(|path| path.join("explorer.exe").to_string_lossy().into_owned()),
                    ),
                    (
                        WindowInfo::new(
                            12,
                            "Calculator",
                            "Calculator",
                            0,
                            WindowBounds::new(0, 0, 300, 400),
                            false,
                            Some(0),
                            WindowState::Minimized,
                        ),
                        None,
                    ),
                ]);
                cx.notify();
            });
        }
        #[cfg(windows)]
        89 => key("ctrl-k", window, cx),
        #[cfg(windows)]
        90 => {
            assert!(view.read(cx).feature_menu_open());
            key("down", window, cx);
            key("enter", window, cx);
            let this = view.read(cx);
            assert_eq!(
                this.local.window_menu.as_ref().unwrap().title,
                "Apply Window Layout"
            );
            replace(&this.action_input.clone(), "quarter", window, cx);
        }
        #[cfg(windows)]
        91 => {
            assert_eq!(view.read(cx).window_menu_items().len(), 4);
            key("escape", window, cx);
            view.update(cx, |this, cx| {
                this.open_window_editor(crate::window_editor::EditorKind::Preset(None), window, cx)
            });
            let inputs = view.read(cx).form_inputs.clone();
            replace(&inputs[0], "Research Tile", window, cx);
            replace(&inputs[3], "5, 10, 60, 80", window, cx);
        }
        #[cfg(windows)]
        92 => {
            assert!(view.read(cx).local.window_config.editor.is_some());
            key("enter", window, cx);
            let this = view.read(cx);
            assert!(
                this.local
                    .window_config
                    .settings
                    .presets
                    .values()
                    .any(|preset| preset.name == "Research Tile")
            );
            replace(&this.input.clone(), "Research Tile", window, cx);
        }
        #[cfg(windows)]
        93 => {
            assert!(
                view.read(cx)
                    .engine
                    .selected()
                    .is_some_and(|command| command.id.local().starts_with("custom-"))
            );
            use ansa_alpha::window_settings::LayoutWindow;
            view.update(cx, |this, cx| {
                this.open_window_editor(
                    crate::window_editor::EditorKind::Layout(
                        None,
                        vec![
                            LayoutWindow {
                                app: "Notepad".into(),
                                title: "Meeting notes — Notepad".into(),
                                display: [0, 0, 1920, 1040],
                                edges: [0, 0, 80, 120],
                                maximized: false,
                                launch: None,
                                artwork: std::env::var_os("WINDIR").map(PathBuf::from).map(
                                    |path| {
                                        path.join("System32/notepad.exe")
                                            .to_string_lossy()
                                            .into_owned()
                                    },
                                ),
                            },
                            LayoutWindow {
                                app: "Terminal".into(),
                                title: "PowerShell".into(),
                                display: [0, 0, 1920, 1040],
                                edges: [80, 0, 120, 120],
                                maximized: false,
                                launch: None,
                                artwork: None,
                            },
                        ],
                    ),
                    window,
                    cx,
                );
            });
            replace(
                &view.read(cx).form_inputs[0].clone(),
                "Research Workspace",
                window,
                cx,
            );
        }
        #[cfg(windows)]
        94 => {
            key("enter", window, cx);
            let this = view.read(cx);
            assert!(
                this.local
                    .window_config
                    .settings
                    .layouts
                    .values()
                    .any(|layout| layout.name == "Research Workspace")
            );
            replace(&this.input.clone(), "Research Workspace", window, cx);
        }
        #[cfg(windows)]
        95 => {
            assert!(
                view.read(cx)
                    .engine
                    .selected()
                    .is_some_and(|command| command.id.local().starts_with("layout-"))
            );
        }
        #[cfg(windows)]
        96 => {
            finish(window, cx, view, 97);
            return;
        }
        _ => unreachable!(),
    }
    let next = stage + 1;
    let capture = match next {
        47 => Some("snippets-empty"),
        48 => Some("scripts-empty"),
        51 => Some("snippets-populated"),
        54 => Some("snippet-edit"),
        62 => Some("snippet-create"),
        68 => Some("script-create"),
        70 => Some("script-preview"),
        74 => Some("scripts-populated"),
        75 => Some("scripts-no-results"),
        79 => Some("script-edit"),
        82 => Some("search-snipp"),
        83 => Some("search-scrit"),
        84 => Some("search-mixed"),
        86 => Some("window-management-catalog"),
        89 => Some("window-switch"),
        90 => Some("window-actions"),
        91 => Some("window-layout-picker"),
        92 => Some("window-custom-editor"),
        94 => Some("window-saved-layout-editor"),
        _ => None,
    };
    if let Some(name) = capture.filter(|name| {
        std::env::var("ANSA_UI_SMOKE_CAPTURE")
            .is_ok_and(|filter| filter == "1" || name.starts_with(&filter))
    }) {
        window
            .spawn(cx, async move |cx| {
                let timer = cx.background_executor();
                timer.timer(std::time::Duration::from_millis(250)).await;
                eprintln!("ANSA_CAPTURE {name}");
                timer.timer(std::time::Duration::from_secs(2)).await;
                let _ = cx.update(|window, cx| step(view, next, appearance_bounds, window, cx));
            })
            .detach();
    } else {
        window.on_next_frame(move |window, cx| step(view, next, appearance_bounds, window, cx));
    }
}

fn finish(window: &mut Window, cx: &mut App, view: Entity<Launcher>, stages: u8) {
    // Escape at the root either hides the launcher or tells the truth
    // about the missing global summon route. No real hotkey
    // registration is required for this assertion.
    key("escape", window, cx);
    let this = view.read(cx);
    #[cfg(any(windows, target_os = "macos"))]
    let hidden = !this.visible && this.engine.is_hidden();
    #[cfg(not(any(windows, target_os = "macos")))]
    let hidden = false;
    assert!(
        hidden
            || this.status.contains("Global summon unavailable")
            || this.status.contains("cannot safely hide"),
        "Escape at the root must hide the launcher or report a truthful dismissal limit: {}",
        this.status
    );
    println!(
        "Ansa interaction smoke: {stages} synthetic widget/action stages passed. No native global-hotkey simulation, clipboard writes, or external process launches."
    );
    cx.quit();
}

fn semantic_search_fixture(launcher: &mut Launcher, cx: &mut Context<Launcher>) {
    use ansa_domain::SearchRole;

    let application_id = CommandId::new("app:semantic-notepad").unwrap();
    let application_path = std::env::var_os("WINDIR")
        .map(PathBuf::from)
        .map(|path| path.join("System32/notepad.exe"))
        .unwrap_or_else(|| PathBuf::from("/usr/bin/gedit"))
        .to_string_lossy()
        .into_owned();
    let mut catalog = daily::builtin_commands();
    catalog.push(
        Command::new(
            application_id.clone(),
            "Notepad",
            CommandKind::Application {
                path: application_path.clone(),
            },
        )
        .with_keywords(["demo"]),
    );
    launcher
        .icon_sources
        .insert(application_id, application_path);
    launcher.replace_catalog(catalog);

    let commands = [
        (
            "clipboard:900",
            "Snippet reference notes",
            "Notepad · 23 characters",
            SearchRole::ClipboardText,
        ),
        (
            "clipboard:901",
            "Scrit examples for the team",
            "Notepad · 27 characters",
            SearchRole::ClipboardText,
        ),
        (
            "clipboard:902",
            "Copied image",
            "Snipping Tool · 1280 × 720 px",
            SearchRole::ClipboardImage,
        ),
        (
            "snippet:example",
            "Customer reply",
            "Thanks for reaching out.",
            SearchRole::Snippet,
        ),
        (
            "script:example",
            "Build notes",
            "Generate local release notes",
            SearchRole::Script,
        ),
        (
            "window:900",
            "Notes – Notepad",
            "Notepad · display 1",
            SearchRole::OpenWindow,
        ),
    ];
    let commands = commands
        .into_iter()
        .map(|(id, title, subtitle, role)| {
            let id = CommandId::new(id).unwrap();
            Command::new(
                id.clone(),
                title,
                CommandKind::Feature {
                    namespace: id.namespace().into(),
                },
            )
            .with_subtitle(subtitle)
            .with_search_role(role)
            .with_keywords(["demo"])
        })
        .collect();
    launcher
        .registry
        .register_provider(ansa_alpha::FeatureCommandProvider::new(
            "semantic-fixture",
            -40,
            commands,
        ));
    cx.notify();
}
