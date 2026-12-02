use super::*;

#[test]
fn checkpoint_listing_observes_each_path_once_and_refreshes_next_time() {
    let _env = crate::storage::lock_test_env();
    let (_home, work) = fixture();
    let first = work.path().join("first");
    let second = work.path().join("second");
    fs::write(&first, b"original first").unwrap();
    fs::write(&second, b"original second").unwrap();
    let mut session = crate::session::Session::create(None, None);
    for index in 0..12 {
        user(&mut session, &format!("input {index}"));
        mutate(
            &session.id,
            &first,
            Some(format!("first {index}").as_bytes()),
        )
        .unwrap();
        mutate(
            &session.id,
            &second,
            Some(format!("second {index}").as_bytes()),
        )
        .unwrap();
    }
    for unavailable in [false, true] {
        if unavailable {
            fs::remove_file(&first).unwrap();
            fs::create_dir(&first).unwrap();
        }
        conversation::OBSERVED_PATHS.with(|count| count.set(0));
        let listed = session.rewind_checkpoints().unwrap();
        assert_eq!(listed.len(), 12);
        assert!(
            listed
                .iter()
                .all(|checkpoint| checkpoint.changed_file_count == 2)
        );
        assert!(
            listed
                .iter()
                .all(|checkpoint| checkpoint.can_restore_files == !unavailable)
        );
        assert_eq!(
            conversation::OBSERVED_PATHS.with(std::cell::Cell::get),
            2,
            "each distinct path must be observed only once per transcript listing"
        );
        conversation::OBSERVED_PATHS.with(|count| count.set(0));
        let legacy = checkpoints(&session.id).unwrap();
        assert!(
            legacy
                .iter()
                .all(|checkpoint| checkpoint.can_restore_files == !unavailable)
        );
        assert_eq!(
            conversation::OBSERVED_PATHS.with(std::cell::Cell::get),
            2,
            "legacy reports need the same per-listing observation sharing"
        );
    }
}
