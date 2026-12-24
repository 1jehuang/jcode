use super::*;
use crate::tui::status_command::Item;
use ratatui::{Terminal, backend::TestBackend};

#[test]
fn status_command_rows_sit_above_the_prompt_and_yield_to_short_windows() {
    let _lock = viewport_snapshot_test_lock();
    let item = Item {
        text: "$1.20 spent".into(),
        ..Default::default()
    };
    let state = TestState {
        input: "my draft".into(),
        status_command_rows: vec![vec![item]],
        ..Default::default()
    };
    let drawn = |height| {
        let mut terminal = Terminal::new(TestBackend::new(60, height)).unwrap();
        terminal
            .draw(|frame| crate::tui::ui::draw(frame, &state))
            .unwrap();
        terminal.backend().to_string()
    };
    let screen = drawn(12);
    let row = screen.find("$1.20 spent").expect("row is drawn");
    assert!(row < screen.find("my draft").unwrap(), "{screen}");

    let short = drawn(11);
    assert!(short.contains("my draft") && !short.contains("$1.20 spent"));
}
