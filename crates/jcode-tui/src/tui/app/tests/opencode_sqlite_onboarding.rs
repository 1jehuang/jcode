#[test]
fn opencode_sqlite_database_alone_is_detected_during_onboarding() {
    with_temp_jcode_home(|| {
        let path = crate::opencode_db::db_path().unwrap();
        drop(crate::opencode_db::fixture::standard(&path));
        assert!(
            super::onboarding_flow::detect_external_cli_oauths()
                .contains(&super::onboarding_flow::ExternalCli::OpenCode)
        );
    });
}
