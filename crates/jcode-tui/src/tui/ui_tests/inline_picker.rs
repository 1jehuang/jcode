use super::*;
use ratatui::backend::TestBackend;
use ratatui::{Terminal, layout::Rect};

/// Render the inline interactive picker for the given state and return the
/// per-row text of the whole buffer.
fn render_inline_picker(state: &TestState, width: u16, height: u16) -> Vec<String> {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("failed to create test terminal");
    terminal
        .draw(|frame| {
            let area = Rect::new(0, 0, width, height);
            crate::tui::ui::inline_interactive_ui::draw_inline_interactive(frame, state, area);
        })
        .expect("failed to draw inline picker");

    let buf = terminal.backend().buffer();
    let mut lines = Vec::with_capacity(height as usize);
    for y in 0..height {
        let mut line = String::with_capacity(width as usize);
        for x in 0..width {
            line.push_str(buf[(x, y)].symbol());
        }
        lines.push(line.trim_end().to_string());
    }
    lines
}

fn model_picker_entry() -> crate::tui::PickerEntry {
    crate::tui::PickerEntry {
        name: "gpt-5.4".to_string(),
        options: vec![crate::tui::PickerOption {
            provider: "openai".to_string(),
            api_method: "oauth".to_string(),
            available: true,
            detail: String::new(),
            estimated_reference_cost_micros: None,
        }],
        action: crate::tui::PickerAction::Model,
        selected_option: 0,
        is_current: true,
        is_default: false,
        is_favorite: false,
        is_memory_model: false,
        recommended: true,
        recommendation_rank: 0,
        usage_score: 0,
        old: false,
        created_date: None,
        effort: None,
    }
}

fn model_picker_state() -> TestState {
    TestState {
        inline_interactive_state: Some(crate::tui::InlineInteractiveState {
            kind: crate::tui::PickerKind::Model,
            filtered: vec![0],
            selected: 0,
            column: 0,
            filter: String::new(),
            preview: false,
            entries: vec![model_picker_entry()],
        }),
        ..Default::default()
    }
}

#[test]
fn model_picker_hotkey_hint_renders_above_the_box() {
    let state = model_picker_state();
    let lines = render_inline_picker(&state, 80, 12);

    // The first non-empty row should be the hotkey hint, and it must sit ABOVE
    // the rounded top border of the picker box (which starts with '╭').
    let hint_row = lines
        .iter()
        .position(|line| line.contains("Ctrl+N favorite"))
        .unwrap_or_else(|| panic!("hotkey hint should be rendered:\n{}", lines.join("\n")));
    let border_row = lines
        .iter()
        .position(|line| line.contains('╭'))
        .expect("picker box top border should be rendered");

    assert!(
        hint_row < border_row,
        "hint (row {hint_row}) should appear above the box top border (row {border_row}):\n{}",
        lines.join("\n")
    );
    // The hint should not be enclosed by the border characters.
    assert!(
        !lines[hint_row].contains('│'),
        "hint row should be outside the box border:\n{}",
        lines[hint_row]
    );
}

fn render_model_suggestions(
    state: &TestState,
    width: u16,
    height: u16,
    input_y: u16,
) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal
        .draw(|frame| {
            let input = Rect::new(0, input_y, width, 1);
            crate::tui::ui::input_ui::draw_command_suggestions_overlay(frame, state, input);
        })
        .unwrap();
    let buf = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect()
}

#[test]
fn model_picker_hint_stays_one_row_at_narrow_widths() {
    // UI chrome never wraps: at narrow widths the target hint must occupy a
    // single logical row, truncated with an ellipsis instead of wrapping.
    for (target, name) in [
        (crate::tui::ModelPickerTarget::Current, "CURRENT"),
        (crate::tui::ModelPickerTarget::Default, "DEFAULT"),
        (crate::tui::ModelPickerTarget::Swarm, "SWARM"),
        (crate::tui::ModelPickerTarget::Memory, "MEMORY"),
    ] {
        for width in [20u16, 40, 80] {
            let mut state = model_picker_state();
            state.model_picker_target = target;
            let lines = render_inline_picker(&state, width, 12);
            let hint_rows = lines.iter().filter(|line| line.contains("Ctrl+T")).count();
            assert_eq!(
                hint_rows,
                1,
                "target {name} at width {width} must render the hint on exactly one row:\n{}",
                lines.join("\n")
            );
            let hint_row = lines
                .iter()
                .find(|line| line.contains("Ctrl+T"))
                .expect("hint row with Ctrl+T");
            assert!(
                hint_row.chars().count() <= width as usize,
                "target {name} hint must be truncated to the terminal width: {hint_row}"
            );
        }
    }
}

#[test]
fn model_suggestions_replace_box_above_input_in_preview_and_focused_modes() {
    for preview in [true, false] {
        let mut state = model_picker_state();
        state.inline_interactive_state.as_mut().unwrap().preview = preview;
        assert_eq!(crate::tui::ui::inline_ui::inline_ui_height(&state, 100), 0);
        let lines = render_model_suggestions(&state, 120, 20, 12);
        let text = lines.join("\n");
        assert!(text.contains("GPT-5.4"), "{text}");
        assert!(text.contains("openai"), "{text}");
        assert!(text.contains("current"), "{text}");
        assert!(text.contains("Ctrl+N favorite"), "{text}");
        assert!(!text.contains('╭') && !text.contains('│'), "{text}");
        assert!(lines[12..].iter().all(|line| line.trim().is_empty()));
    }
}

#[test]
fn model_suggestions_keep_selection_visible_on_short_terminals() {
    let mut state = model_picker_state();
    let picker = state.inline_interactive_state.as_mut().unwrap();
    picker.entries = (0..20)
        .map(|i| {
            let mut entry = model_picker_entry();
            entry.name = format!("custom-model-{i}");
            entry
        })
        .collect();
    picker.filtered = (0..20).collect();
    picker.selected = 17;
    for height in [1, 2, 3, 10] {
        let lines = render_model_suggestions(&state, 120, 20, height);
        let text = lines.join("\n");
        assert!(text.contains("▸ custom-model-17"), "{text}");
        assert!(
            lines[height as usize..]
                .iter()
                .all(|line| line.trim().is_empty())
        );
    }
    assert!(
        render_model_suggestions(&state, 120, 20, 0)
            .iter()
            .all(|line| line.trim().is_empty())
    );
}

#[test]
fn loading_model_picker_renders_a_message_not_a_selection() {
    let mut state = model_picker_state();
    let picker = state.inline_interactive_state.as_mut().unwrap();
    picker.entries.clear();
    picker.filtered.clear();
    picker.filter = "gpt".to_string();
    let text = render_model_suggestions(&state, 100, 20, 12).join("\n");
    assert!(text.contains("Loading models…"), "{text}");
    assert!(
        !text.contains('▸') && !text.contains("Enter select"),
        "{text}"
    );
}

#[test]
fn model_suggestions_show_empty_filter_and_route_notices() {
    let mut state = model_picker_state();
    let route = &mut state.inline_interactive_state.as_mut().unwrap().entries[0].options[0];
    route.available = false;
    route.detail = "Login required".to_string();
    let text = render_model_suggestions(&state, 100, 20, 12).join("\n");
    assert!(text.contains("unavailable · Login required"), "{text}");
    state
        .inline_interactive_state
        .as_mut()
        .unwrap()
        .filtered
        .clear();
    let text = render_model_suggestions(&state, 100, 20, 12).join("\n");
    assert!(text.contains("No matching models"), "{text}");
}

#[test]
fn non_model_pickers_still_reserve_inline_panel_height() {
    let mut state = model_picker_state();
    state.inline_interactive_state.as_mut().unwrap().kind = crate::tui::PickerKind::Login;
    assert!(crate::tui::ui::inline_ui::inline_ui_height(&state, 100) > 0);
    assert!(
        render_model_suggestions(&state, 100, 20, 12)
            .iter()
            .all(|line| line.trim().is_empty())
    );
}

#[test]
fn model_suggestions_full_frame_keeps_composer_position() {
    // The composer row is layout-driven, and this test compares two frames
    // against each other, so sibling pollution shifts it between renders:
    //   1. JCODE_SSH_REMOTE flips the header between SSH mode (one row) and
    //      local account-router mode (two rows). The ssh_inline_picker tests
    //      set it process-wide, and without the env lock their window can land
    //      between this test's two renders.
    //   2. The header account inventory is loaded in the background from the
    //      ambient JCODE_HOME, so real machine credentials can appear (or
    //      not) between the two renders.
    //   3. Leftover render state (flicker history, scrollbar hysteresis)
    //      changes the notification row between renders.
    // Hold the env lock before the render lock (env-then-render order) and run
    // in local mode, pin the inventory empty, and reset the shared render
    // state so both frames below compare the same world.
    let _env = crate::storage::lock_test_env();
    struct RestoreSshRemote(Option<std::ffi::OsString>);
    impl Drop for RestoreSshRemote {
        fn drop(&mut self) {
            if let Some(host) = self.0.take() {
                crate::env::set_var("JCODE_SSH_REMOTE", host);
            }
        }
    }
    let previous_ssh = jcode_env::var_os("JCODE_SSH_REMOTE");
    crate::env::remove_var("JCODE_SSH_REMOTE");
    let _restore_ssh = RestoreSshRemote(previous_ssh);
    let _lock = viewport_snapshot_test_lock();
    let _inventory = crate::tui::ui::header::scoped_empty_inventory_for_tests();
    crate::tui::ui::clear_test_render_state_for_tests();
    let mut state = model_picker_state();
    state.input = "/model ".to_string();
    state.display_messages = vec![DisplayMessage::user("hello".to_string())];
    state.inline_interactive_state.as_mut().unwrap().preview = true;
    let render = |state: &TestState| {
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, state))
            .unwrap();
        let buf = terminal.backend().buffer();
        (0..40)
            .map(|y| (0..120).map(|x| buf[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
    };
    let with_picker = render(&state);
    state.inline_interactive_state = None;
    let without_picker = render(&state);
    let input_row = |lines: &[String]| {
        lines
            .iter()
            .position(|line| line.contains("> /model"))
            .unwrap()
    };
    assert_eq!(input_row(&with_picker), input_row(&without_picker));
    let model_row = with_picker
        .iter()
        .position(|line| line.contains("GPT-5.4"))
        .unwrap();
    assert!(
        model_row < input_row(&with_picker),
        "{}",
        with_picker.join("\n")
    );
}

#[test]
fn model_suggestions_show_focused_filter_and_route_focus() {
    let mut state = model_picker_state();
    let picker = state.inline_interactive_state.as_mut().unwrap();
    picker.filter = "gpt".to_string();
    picker.column = 1;
    let lines = crate::tui::ui::inline_interactive_ui::model_suggestion_lines(
        picker,
        10,
        Default::default(),
    );
    let text = lines
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("Filter: gpt"), "{text}");
    assert!(text.contains("↑↓ route"), "{text}");
    assert!(
        lines[0]
            .spans
            .iter()
            .any(|span| span.content.contains("openai")
                && span.style.add_modifier.contains(Modifier::UNDERLINED))
    );
}

#[test]
fn model_picker_renders_configured_short_label_instead_of_raw_id() {
    let _guard = crate::storage::lock_test_env();
    let temp = tempfile::tempdir().expect("tempdir");
    let prev_home = jcode_env::var_os("JCODE_HOME");
    let prev_marker = jcode_env::var_os("JCODE_NAMED_PROVIDER_PROFILE");
    crate::env::set_var("JCODE_HOME", temp.path());
    crate::env::set_var("JCODE_NAMED_PROVIDER_PROFILE", "label-gw");
    crate::config::Config::invalidate_cache();

    let config_path = crate::config::Config::path().expect("config path");
    std::fs::create_dir_all(config_path.parent().expect("config parent"))
        .expect("create config parent");
    std::fs::write(
        &config_path,
        r#"
[providers.label-gw]
type = "openai-compatible"
base_url = "https://gateway.example.test/v1"

[[providers.label-gw.models]]
id = "vendor/my-model"
name = "Juno"
"#,
    )
    .expect("write config");

    let mut state = model_picker_state();
    let picker = state.inline_interactive_state.as_mut().unwrap();
    picker.entries[0].name = "vendor/my-model".to_string();
    picker.entries[0].options[0].provider = "label-gw".to_string();
    picker.entries[0].options[0].api_method = "openai-compatible:label-gw".to_string();

    let lines = render_inline_picker(&state, 80, 12);
    let text = lines.join("\n");
    assert!(
        text.contains("Juno"),
        "configured label should be rendered:\n{text}"
    );
    assert!(
        !text.contains("vendor/my-model"),
        "raw id should not be the visible row title:\n{text}"
    );

    // The row's own provider still resolves the configured label without the
    // profile env marker: remote clients render the daemon's routes and never
    // carry that marker, so dropping it must not fall back to the raw id.
    crate::env::remove_var("JCODE_NAMED_PROVIDER_PROFILE");
    let lines = render_inline_picker(&state, 80, 12);
    let text = lines.join("\n");
    assert!(
        text.contains("Juno"),
        "row provider keeps the configured label:\n{text}"
    );
    assert!(
        !text.contains("vendor/my-model"),
        "raw id must stay hidden without the profile env marker:\n{text}"
    );

    if let Some(prev_home) = prev_home {
        crate::env::set_var("JCODE_HOME", prev_home);
    } else {
        crate::env::remove_var("JCODE_HOME");
    }
    if let Some(prev_marker) = prev_marker {
        crate::env::set_var("JCODE_NAMED_PROVIDER_PROFILE", prev_marker);
    } else {
        crate::env::remove_var("JCODE_NAMED_PROVIDER_PROFILE");
    }
    crate::config::Config::invalidate_cache();
}
