use jcode_storage::jcode_dir;

fn lock_env() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(unix)]
#[test]
fn test_binary_without_jcode_home_redirects_real_home() {
    let _lock = lock_env();
    let real_home = jcode_sys::passwd_home_dir(jcode_sys::getuid()).expect("passwd home");
    let _jcode_home = jcode_env::EnvVarGuard::remove("JCODE_HOME");
    let _home = jcode_env::EnvVarGuard::set("HOME", &real_home);

    let dir = jcode_dir().expect("jcode dir");
    assert_ne!(dir, real_home.join(".jcode"));
    assert!(dir.starts_with(std::env::temp_dir()));
}

#[test]
fn explicit_jcode_home_still_wins() {
    let _lock = lock_env();
    let temp = tempfile::tempdir().expect("tempdir");
    let _jcode_home = jcode_env::EnvVarGuard::set("JCODE_HOME", temp.path());

    assert_eq!(jcode_dir().expect("jcode dir"), temp.path());
}
