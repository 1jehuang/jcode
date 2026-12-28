use super::*;
use unicode_width::UnicodeWidthStr;

const NOW: u64 = 1_800_000_000;

fn dump(state: &Dashboard, view: &View, width: u16, height: u16) -> String {
    let out = dump_frame(width, height, |f| render::draw(f, state, view, false)).unwrap();
    assert_eq!(out.lines().count(), usize::from(height));
    assert!(
        out.lines().all(|l| l.width() == usize::from(width)),
        "{out}"
    );
    out
}

fn key(state: &Dashboard, view: &mut View, code: KeyCode) -> bool {
    let mut refresh = false;
    assert!(state.on_key(
        view,
        event::KeyEvent::new(code, KeyModifiers::NONE),
        &mut refresh
    ));
    refresh
}

#[test]
fn sample_fits_wide_narrow_short_and_zoomed_screens() {
    let mut state = Dashboard {
        demo: true,
        ..Default::default()
    };
    let mut view = View::default();
    state.update(&mut view, ecs::demo(NOW), NOW);
    for (w, h) in [(120, 34), (80, 20), (64, 24)] {
        let out = dump(&state, &view, w, h);
        for label in [
            "Jcode Sandbox",
            "Demo",
            "WARM",
            "STARTING",
            "STOPPED",
            "jcode-execution:12",
            "1 vCPU · 2048 MiB",
            "3h 52m",
        ] {
            assert!(out.contains(label), "missing {label}: {out}");
        }
        if w >= 80 {
            assert!(!out.contains('…'), "{out}");
        }
    }
    for (w, h) in [(1, 1), (24, 6), (42, 12)] {
        dump(&state, &view, w, h);
    }
    assert!(!key(&state, &mut view, KeyCode::Char('r')));
    key(&state, &mut view, KeyCode::Enter);
    let expanded = dump(&state, &view, 50, 21);
    assert!(expanded.contains("~Hard end") && expanded.contains("Startup    34s"));
}

#[test]
fn refresh_keeps_task_identity_and_filter_moves_stay_in_bounds() {
    let mut state = Dashboard::default();
    let mut view = View::default();
    state.update(&mut view, ecs::demo(NOW), NOW);
    key(&state, &mut view, KeyCode::Char('l'));
    key(&state, &mut view, KeyCode::Down);
    key(&state, &mut view, KeyCode::Down);
    assert_eq!(view.cursor[0], 1);
    let mut reordered = ecs::demo(NOW).unwrap();
    reordered.swap(0, 1);
    state.update(&mut view, Ok(reordered), NOW);
    assert_eq!(view.cursor[0], 0);
    assert!(key(&state, &mut view, KeyCode::Char('r')));
    key(&state, &mut view, KeyCode::Tab);
    key(&state, &mut view, KeyCode::End);
    let out = dump(&state, &view, 80, 17);
    assert!(
        out.contains("› STOPPED") && out.contains("137  UserInitiated"),
        "{out}"
    );
    key(&state, &mut view, KeyCode::Char('h'));
    assert_eq!(view.cursor[0], 0);
}

#[test]
fn failed_reads_never_look_cold_and_preserve_the_last_good_snapshot() {
    let mut state = Dashboard::default();
    let mut view = View::default();
    assert!(dump(&state, &view, 80, 20).contains("Loading"));
    state.update(&mut view, Err("No AWS CLI"), NOW);
    let offline = dump(&state, &view, 80, 20);
    assert!(offline.contains("Offline") && !offline.contains("Cold"));
    state.update(&mut view, ecs::demo(NOW), NOW);
    state.update(&mut view, Err("No AWS CLI"), NOW + 60);
    let stale = dump(&state, &view, 120, 20);
    assert!(stale.contains("Stale") && stale.contains("7m 32s"));
    assert_eq!(state.updated, Some(NOW));
    let stopped = ecs::demo(NOW).unwrap().into_iter().skip(2).collect();
    state.update(&mut view, Ok(stopped), NOW);
    let recent = dump(&state, &view, 120, 20);
    assert!(recent.contains("Cold") && recent.contains("STOPPED") && !recent.contains("Stale"));
    state.update(&mut view, Ok(Vec::new()), NOW);
    let empty = dump(&state, &view, 80, 20);
    assert!(empty.contains("Cold") && empty.contains("No live or recently stopped tasks"));
}
