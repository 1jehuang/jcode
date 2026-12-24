use super::*;
use crate::tui::status_command::Item;
use ratatui::{Terminal, backend::TestBackend};

fn drawn(state: &TestState, height: u16) -> Vec<String> {
    let mut terminal = Terminal::new(TestBackend::new(60, height)).unwrap();
    terminal
        .draw(|frame| crate::tui::ui::draw(frame, state))
        .unwrap();
    let buffer = terminal.backend().buffer();
    (0..height)
        .map(|y| (0..60).map(|x| buffer[(x, y)].symbol()).collect())
        .collect()
}

#[test]
fn status_command_rows_sit_above_the_prompt_and_yield_to_short_windows() {
    let _lock = viewport_snapshot_test_lock();
    let item = |text: &str, fill| Item {
        text: text.into(),
        fill,
        ..Default::default()
    };
    let mut state = TestState {
        input: "my draft".into(),
        ..Default::default()
    };
    let without = drawn(&state, 24);
    state.status_command_rows = vec![vec![
        item("$1.20 spent", false),
        item("", true),
        item("Review", false),
    ]];
    let with = drawn(&state, 24);
    let row = with
        .iter()
        .position(|line| line.contains("$1.20 spent"))
        .unwrap();
    assert!(with[row].trim_end().ends_with("Review"), "{with:#?}");
    let prompt = with.iter().position(|l| l.contains("my draft")).unwrap();
    assert!(row < prompt, "{with:#?}");
    assert!(without.iter().all(|line| !line.contains("Review")));

    let short = drawn(&state, 11);
    assert!(short.iter().any(|line| line.contains("my draft")));
    assert!(short.iter().all(|line| !line.contains("$1.20 spent")));
}
