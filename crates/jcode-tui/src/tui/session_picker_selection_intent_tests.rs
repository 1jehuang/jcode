//! Explicit selection intent survives cached-to-fresh resume updates.

use super::*;

struct ProjectScopeRefreshEnv {
    home: Option<std::ffi::OsString>,
    scope: Option<std::ffi::OsString>,
    temp: tempfile::TempDir,
}

impl ProjectScopeRefreshEnv {
    fn new(enabled: bool) -> Self {
        let temp = tempfile::tempdir().expect("test home");
        let guard = Self {
            home: std::env::var_os("JCODE_HOME"),
            scope: std::env::var_os("JCODE_RESUME_PROJECT_SCOPE"),
            temp,
        };
        crate::env::set_var("JCODE_HOME", guard.temp.path());
        crate::env::set_var("JCODE_RESUME_PROJECT_SCOPE", enabled.to_string());
        crate::config::Config::invalidate_cache();
        guard
    }
}

impl Drop for ProjectScopeRefreshEnv {
    fn drop(&mut self) {
        for (name, previous) in [
            ("JCODE_HOME", &self.home),
            ("JCODE_RESUME_PROJECT_SCOPE", &self.scope),
        ] {
            match previous {
                Some(value) => crate::env::set_var(name, value),
                None => crate::env::remove_var(name),
            }
        }
        crate::config::Config::invalidate_cache();
    }
}

fn project_scope_session(id: &str, dir: &str, minutes_ago: i64) -> SessionInfo {
    let mut session = make_session(id, id, false, SessionStatus::Closed);
    session.title = id.to_string();
    session.working_dir = Some(dir.to_string());
    session.last_message_time = Utc::now() - ChronoDuration::minutes(minutes_ago);
    session
}

fn assert_cached_selection(
    enabled: bool,
    interact: impl FnOnce(&mut SessionPicker),
    expected: &str,
    scoped: bool,
) {
    let _lock = crate::storage::lock_test_env();
    let _env = ProjectScopeRefreshEnv::new(enabled);
    let first = project_scope_session("outside_first", "/work/elsewhere", 1);
    let second = project_scope_session("outside_second", "/work/elsewhere", 2);
    let mut picker = SessionPicker::loading();
    picker.set_current_dir(Some("/work/project".to_string()));
    picker.activate_search();
    picker
        .apply_session_list_update(SessionListUpdate::Cached((
            Vec::new(),
            vec![first.clone(), second.clone()],
        )))
        .unwrap();
    let text = rendered_text(&mut picker);
    assert!(text.contains("outside_first"), "{text}");
    assert_eq!(picker.selected_session().unwrap().id, "outside_first");
    interact(&mut picker);
    picker
        .apply_session_list_update(SessionListUpdate::Fresh(Ok((
            Vec::new(),
            vec![
                project_scope_session("fresh_project", "/work/project", 0),
                second,
                first,
            ],
        ))))
        .unwrap();
    assert_eq!(
        picker.filter_mode,
        if scoped {
            SessionFilterMode::CurrentDir
        } else {
            SessionFilterMode::All
        }
    );
    wait_for_picker_search(&mut picker);
    assert_eq!(picker.selected_session().unwrap().id, expected);
    assert!(rendered_text(&mut picker).contains(expected));
    let mut action = picker
        .handle_overlay_key(KeyCode::Enter, KeyModifiers::empty())
        .unwrap();
    if picker.search_submission_pending() {
        // Enter waits for the typed query's search to settle. Ending the
        // follow window must still resolve to the typed target, not another.
        picker.search_selection.expire_for_test();
        action = picker
            .poll_search_submission()
            .unwrap_or(OverlayAction::Continue);
    }
    assert!(matches!(
        action,
        OverlayAction::Selected(
            PickerResult::SelectedInCurrentTerminal(targets)
                | PickerResult::SelectedInNewTerminal(targets)
        ) if matches!(targets.as_slice(), [ResumeTarget::JcodeSession { session_id }]
                if session_id == expected)
    ));
}

#[test]
fn test_project_scope_refresh_scopes_untouched_automatic_cached_highlight() {
    assert_cached_selection(true, |_| {}, "fresh_project", true);
}

#[test]
fn test_project_scope_refresh_keeps_automatic_highlight_when_scope_disabled() {
    assert_cached_selection(false, |_| {}, "outside_first", false);
}

#[test]
fn test_project_scope_refresh_keeps_boundary_and_returned_keyboard_selection() {
    for keys in [vec![KeyCode::Up], vec![KeyCode::Down, KeyCode::Up]] {
        assert_cached_selection(
            true,
            |picker| {
                for key in keys {
                    picker
                        .handle_overlay_key(key, KeyModifiers::empty())
                        .unwrap();
                }
            },
            "outside_first",
            false,
        );
    }
}

#[test]
fn test_project_scope_refresh_keeps_direct_navigation_at_both_boundaries() {
    for bottom in [false, true] {
        assert_cached_selection(
            true,
            |picker| {
                if bottom {
                    picker.next();
                    picker.next();
                } else {
                    picker.previous();
                }
            },
            if bottom {
                "outside_second"
            } else {
                "outside_first"
            },
            false,
        );
    }
}

#[test]
fn test_project_scope_refresh_keeps_mouse_selection_including_boundary() {
    for (kind, expected) in [
        (MouseEventKind::ScrollUp, "outside_first"),
        (MouseEventKind::ScrollDown, "outside_second"),
    ] {
        assert_cached_selection(
            true,
            |picker| {
                let area = picker.last_list_area.expect("rendered list area");
                picker.handle_overlay_mouse(crossterm::event::MouseEvent {
                    kind,
                    column: area.x + 1,
                    row: area.y + 1,
                    modifiers: KeyModifiers::empty(),
                });
            },
            expected,
            false,
        );
    }
}

#[test]
fn test_project_scope_refresh_keeps_marked_and_unmarked_cached_selection() {
    for toggles in [1, 2] {
        assert_cached_selection(
            true,
            |picker| {
                picker.search_active = false;
                for _ in 0..toggles {
                    picker
                        .handle_overlay_key(KeyCode::Char(' '), KeyModifiers::empty())
                        .unwrap();
                }
            },
            "outside_first",
            false,
        );
    }
}

#[test]
fn test_project_scope_refresh_keeps_explicit_all_choice_with_nonempty_cache() {
    assert_cached_selection(
        true,
        |picker| {
            picker.cycle_filter_mode();
            picker.cycle_filter_mode_backwards();
            assert!(picker.filter_mode_user_chosen);
        },
        "outside_first",
        false,
    );
}

#[test]
fn test_project_scope_refresh_preserves_typed_target_without_arrow_navigation() {
    assert_cached_selection(
        true,
        |picker| {
            for c in "outside_first".chars() {
                picker
                    .handle_overlay_key(KeyCode::Char(c), KeyModifiers::empty())
                    .unwrap();
            }
        },
        "outside_first",
        false,
    );
}

#[test]
fn test_project_scope_refresh_preserves_connected_group_selection() {
    let _lock = crate::storage::lock_test_env();
    let _env = ProjectScopeRefreshEnv::new(true);
    let connected = project_scope_session("connected", "/work/elsewhere", 1);
    let group = ServerGroup {
        name: "connected-server".to_string(),
        icon: String::new(),
        version: "test".to_string(),
        git_hash: "test".to_string(),
        is_running: true,
        sessions: vec![connected],
    };
    let mut picker = SessionPicker::loading();
    picker.set_current_dir(Some("/work/project".to_string()));
    picker.set_current_session_id(Some("connected".to_string()));
    picker
        .apply_session_list_update(SessionListUpdate::Cached((vec![group.clone()], Vec::new())))
        .unwrap();
    picker.previous();
    assert_eq!(picker.selected_session().unwrap().id, "connected");
    picker
        .apply_session_list_update(SessionListUpdate::Fresh(Ok((
            vec![group],
            vec![project_scope_session("fresh_project", "/work/project", 0)],
        ))))
        .unwrap();
    assert_eq!(picker.filter_mode, SessionFilterMode::All);
    assert_eq!(picker.selected_session().unwrap().id, "connected");
    assert!(picker.session_is_current(picker.selected_session().unwrap()));
}

fn rendered_text(picker: &mut SessionPicker) -> String {
    let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(200, 30)).unwrap();
    terminal.draw(|frame| picker.render(frame)).unwrap();
    terminal
        .backend()
        .buffer()
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect()
}

fn wait_for_picker_search(picker: &mut SessionPicker) {
    picker.poll_transcript_search();
    super::super::wait_for_picker_search(picker);
}

#[test]
fn test_project_scope_refresh_scopes_first_nonempty_result_after_empty_cache() {
    for key in [None, Some(KeyCode::Up), Some(KeyCode::Down)] {
        let _lock = crate::storage::lock_test_env();
        let _env = ProjectScopeRefreshEnv::new(true);
        let mut picker = SessionPicker::loading();
        picker.set_current_dir(Some("/work/project".to_string()));
        picker.activate_search();
        if let Some(key) = key {
            picker.handle_overlay_key(key, KeyModifiers::NONE).unwrap();
        }
        picker
            .apply_session_list_update(SessionListUpdate::Cached((Vec::new(), Vec::new())))
            .unwrap();
        assert!(picker.selected_session().is_none());
        if let Some(key) = key {
            picker.handle_overlay_key(key, KeyModifiers::NONE).unwrap();
        }
        picker
            .apply_session_list_update(SessionListUpdate::Fresh(Ok((
                Vec::new(),
                vec![
                    project_scope_session("outside", "/work/elsewhere", 0),
                    project_scope_session("here", "/work/project", 1),
                ],
            ))))
            .unwrap();
        assert_eq!(picker.filter_mode, SessionFilterMode::CurrentDir, "{key:?}");
        assert_eq!(visible_ids(&picker), vec!["here".to_string()]);
    }
}

#[test]
fn test_project_scope_refresh_preserves_explicit_all_choice_after_empty_cache() {
    let _lock = crate::storage::lock_test_env();
    let _env = ProjectScopeRefreshEnv::new(true);
    let mut picker = SessionPicker::loading();
    picker.set_current_dir(Some("/work/project".to_string()));
    picker.activate_search();
    picker.cycle_filter_mode();
    picker.cycle_filter_mode_backwards();
    picker
        .apply_session_list_update(SessionListUpdate::Cached((Vec::new(), Vec::new())))
        .unwrap();
    picker
        .apply_session_list_update(SessionListUpdate::Fresh(Ok((
            Vec::new(),
            vec![
                project_scope_session("outside", "/work/elsewhere", 0),
                project_scope_session("here", "/work/project", 1),
            ],
        ))))
        .unwrap();
    assert!(picker.filter_mode_user_chosen);
    assert_eq!(picker.filter_mode, SessionFilterMode::All);
    assert_eq!(visible_ids(&picker).len(), 2);
}

fn visible_ids(picker: &SessionPicker) -> Vec<String> {
    picker
        .visible_session_iter()
        .map(|session| session.id.clone())
        .collect()
}
