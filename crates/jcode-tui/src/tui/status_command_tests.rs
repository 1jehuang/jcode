use super::*;

fn rows(json: &str) -> Vec<Row> {
    parse_update(json.as_bytes()).unwrap()
}

const BAND: &str = r#"{"rows":[[
    {"text":"● full","click":"level"},{"text":"$1.20 编译器"},
    {"fill":true},
    {"text":"Review","submit":"/review"},{"text":"Copy","copy":"x"}
]]}"#;

#[test]
fn rows_never_exceed_the_width_and_keep_the_right_side() {
    let rows = rows(BAND);
    for width in 0..80 {
        let line = &lines(&rows, width)[0];
        assert!(line.width() <= width as usize, "{width}: {line}");
        if width >= 12 {
            assert!(
                line.to_string().ends_with("Review  Copy"),
                "{width}: {line}"
            );
        }
    }
    assert!(
        lines(&rows, 60)[0]
            .to_string()
            .starts_with("● full  $1.20 编译器  ")
    );
}

#[test]
fn clicks_land_on_the_drawn_item_only() {
    let rows = rows(BAND);
    let at = |column| item_at(&rows, 60, column, 0).map(|item| item.text.as_str());
    assert_eq!(at(0), Some("● full"));
    assert_eq!(at(5), Some("● full"));
    assert_eq!(at(6), None, "gap");
    assert_eq!(at(9), None, "text without an action");
    assert_eq!(at(48), Some("Review"));
    assert_eq!(at(59), Some("Copy"));
    assert_eq!(item_at(&rows, 60, 0, 1), None);
}

#[test]
fn updates_are_bounded_and_carry_no_control_characters() {
    let many = format!(r#"{{"rows":[{}]}}"#, vec!["[]"; 9].join(","));
    assert_eq!(rows(&many).len(), MAX_ROWS);
    assert_eq!(
        rows(r#"{"rows":[[{"text":"a\u001b[31m\nb"}]]}"#)[0][0].text,
        "a[31mb"
    );
    assert!(rows("{}").is_empty());
    assert!(parse_update(b"not json").is_err());
}

#[cfg(unix)]
async fn wait_for(poller: &mut Poller, command: &str, session: &str, expected: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        poller.refresh(Some(command), Some(session), None);
        let text: String = lines(poller.rows(), 80)
            .iter()
            .map(Line::to_string)
            .collect();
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

    let mut poller = Poller::default();
    poller.refresh(Some("/nonexistent/status-command"), Some("ses"), None);
    assert!(poller.process.is_none() && poller.rows().is_empty());
}
