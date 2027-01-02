use super::*;
use ratatui::{Terminal, backend::TestBackend};

fn rows(json: &str) -> Vec<Row> {
    parse_update(json.as_bytes()).unwrap()
}

const BAND: &str = r#"{"rows":[[
    {"text":"● full","click":"level"},{"text":"$1.20 编译器"},
    {"fill":true},
    {"text":"Review","submit":"/review"},{"text":"Copy","copy":"x"}
]]}"#;

#[test]
fn rows_fit_the_width_and_the_right_side_stays_clickable() {
    let rows = rows(BAND);
    let mut terminal = Terminal::new(TestBackend::new(80, 1)).unwrap();
    let mut draw_at = |width| {
        let mut buttons = Vec::new();
        terminal
            .draw(|frame| buttons = draw(frame, &rows, Rect::new(0, 0, width, 1)))
            .unwrap();
        let cell = |x| terminal.backend().buffer()[(x, 0)].symbol();
        assert!((width..80).all(|x| cell(x) == " "), "drew past {width}");
        ((0..width).map(cell).collect::<String>(), buttons)
    };
    for width in 0..80 {
        let (line, _) = draw_at(width);
        assert!(width < 12 || line.ends_with("Review  Copy"), "{line}");
    }
    assert!(draw_at(19).0.starts_with("● fu…"));

    let (line, buttons) = draw_at(60);
    assert!(line.starts_with("● full  $1.20 编"), "{line}");
    let cells: Vec<_> = buttons
        .iter()
        .map(|(cells, i)| (cells.x, cells.width, &*i.text))
        .collect();
    assert_eq!(
        cells,
        [(0, 6, "● full"), (48, 6, "Review"), (56, 4, "Copy")]
    );
}

#[test]
fn updates_are_bounded_and_carry_no_control_characters() {
    let many = format!(r#"{{"rows":[{}]}}"#, vec!["[]"; 9].join(","));
    assert_eq!(rows(&many).len(), MAX_ROWS);
    let escape = rows(r#"{"rows":[[{"text":"a\u001b[31m\nb"}]]}"#);
    assert_eq!(escape[0][0].text, "a[31mb");
}

#[cfg(unix)]
async fn wait_for(poller: &mut Poller, command: &str, session: &str, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        poller.refresh(Some(command), Some(session), None);
        let text: String = poller.rows().iter().flatten().map(|i| &*i.text).collect();
        if text == expected {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "wanted {expected:?}, have {text:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn process_gets_the_session_and_its_clicks() {
    let command = r#"sh -c 'echo "{\"rows\":[[{\"text\":\"$JCODE_STATUS_SESSION_ID\"}]]}"; echo garbage; while read -r line; do case "$line" in "{\"click\":\"board\"}") echo "{\"rows\":[[{\"text\":\"clicked\"}]]}";; esac; done'"#;
    let mut poller = Poller::default();
    wait_for(&mut poller, command, "ses_a", "ses_a").await;
    poller.click("board");
    wait_for(&mut poller, command, "ses_a", "clicked").await;

    // Another session starts over with its own process.
    poller.refresh(Some(command), Some("ses_b"), None);
    assert!(poller.rows().is_empty());
    wait_for(&mut poller, command, "ses_b", "ses_b").await;

    assert!(poller.refresh(None, Some("ses_b"), None));
    assert!(poller.rows().is_empty() && poller.process.is_none());
}

#[cfg(unix)]
#[tokio::test]
async fn one_shot_output_stays_and_a_failing_command_stays_hidden() {
    let mut poller = Poller::default();
    let command = r#"echo '{"rows":[[{"text":"once"}]]}'"#;
    wait_for(&mut poller, command, "ses", "once").await;
    while poller.process.is_some() {
        poller.refresh(Some(command), Some("ses"), None);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(poller.rows().len(), 1);
    assert!(!poller.refresh(Some(command), Some("ses"), None));
    assert!(
        poller.process.is_none(),
        "restart waits for the retry interval"
    );
    assert!(poller.refresh(Some(command), Some("other"), None));
    assert!(poller.rows().is_empty(), "rows of the previous session");

    let mut poller = Poller::default();
    poller.refresh(Some("/nonexistent/status-command"), Some("ses"), None);
    assert!(poller.process.is_none() && poller.rows().is_empty());
}
