use super::*;

#[test]
fn managed_command_fails_when_its_private_config_cannot_be_prepared() {
    let _lock = crate::storage::lock_test_env();
    let home = tempfile::tempdir().unwrap();
    // A file where the private folder belongs.
    std::fs::write(home.path().join("cloud"), "").unwrap();
    let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
    let options = SshOptions::new(crate::cli::cloud_managed::HOST, "jcode").unwrap();
    assert!(options.command().is_err());
}
