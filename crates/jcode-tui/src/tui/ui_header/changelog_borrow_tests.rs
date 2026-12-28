use super::*;

#[test]
fn changelog_borrow_matches_owned_snapshot_and_refreshes_override() {
    let _lock = crate::tui::ui::render_state_test_lock();
    for count in [0, 1, 2, 7, 8, 9, 100] {
        let entries: Vec<String> = (0..count)
            .map(|i| format!("Update {i}: 界 👩‍💻 {}", "long subject ".repeat(12)))
            .collect();
        let snapshot = entries.clone();
        let _override = scoped_unseen_changelog_entries_override_for_tests(entries);
        for width in [0, 20, 21, 40, 80, 240] {
            for height in [0, 2, 3, 4, 9, 10, 20] {
                let expected = if width <= 20 || height < 3 {
                    Vec::new()
                } else {
                    updates_box_lines_from_entries(width as usize, height, &snapshot)
                };
                assert_eq!(build_updates_box_lines(width, height), expected);
            }
        }
    }
    // A previously rendered result owns its text and survives replacement.
    let _override = scoped_unseen_changelog_entries_override_for_tests(vec!["first".into()]);
    let first = build_updates_box_lines(80, 10);
    set_unseen_changelog_entries_override_for_tests(Some(vec!["second".into()]));
    let second = build_updates_box_lines(80, 10);
    assert_ne!(first, second);
    assert!(first.iter().any(|line| line.to_string().contains("first")));
    assert!(
        second
            .iter()
            .any(|line| line.to_string().contains("second"))
    );
}

#[test]
fn changelog_borrow_eliminates_snapshot_allocations() {
    let _lock = crate::tui::ui::render_state_test_lock();
    let entries: Vec<String> = (0..100).map(|i| format!("entry {i}")).collect();
    let vector_pointer = entries.as_ptr();
    let string_pointers: Vec<_> = entries.iter().map(|entry| entry.as_ptr()).collect();
    let _override = scoped_unseen_changelog_entries_override_for_tests(entries);
    with_unseen_changelog_entries(|borrowed| {
        assert_eq!(borrowed.as_ptr(), vector_pointer);
        for (entry, pointer) in borrowed.iter().zip(&string_pointers) {
            assert_eq!(entry.as_ptr(), *pointer);
        }
        // Count the allocations specifically removed, not the unchanged
        // output allocations: Vec::clone allocates one buffer plus one for
        // each nonempty String. Pointer identity proves none is copied now.
        let old_snapshot = borrowed.to_vec();
        let old_allocations = usize::from(!old_snapshot.is_empty())
            + old_snapshot
                .iter()
                .filter(|entry| !entry.is_empty())
                .count();
        assert_ne!(old_snapshot.as_ptr(), vector_pointer);
        assert_eq!(old_allocations, 101);
        assert_eq!(old_snapshot, borrowed);
        eprintln!(
            "changelog snapshot allocations: old={old_allocations}, borrowed=0 (100 entries)"
        );
    });
}
