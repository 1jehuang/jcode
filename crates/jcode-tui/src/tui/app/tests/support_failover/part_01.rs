use super::*;

#[path = "file_chips_restore.rs"]
mod file_chips_restore;
use crate::bus::{
    BackgroundTaskCompleted, BackgroundTaskProgress, BackgroundTaskProgressEvent,
    BackgroundTaskProgressKind, BackgroundTaskProgressSource, BackgroundTaskStatus, BusEvent,
    ClientMaintenanceAction, InputShellCompleted, SessionUpdateStatus, UpdateStatus,
};
use crate::tui::TuiState;
use ratatui::backend::Backend;
use ratatui::layout::Rect;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc as StdArc, Mutex as StdMutex};
use std::time::{Duration, Instant};

fn cleanup_background_task_files(task_id: &str) {
    let task_dir = std::env::temp_dir().join("jcode-bg-tasks");
    let _ = std::fs::remove_file(task_dir.join(format!("{}.status.json", task_id)));
    let _ = std::fs::remove_file(task_dir.join(format!("{}.output", task_id)));
}

pub(super) fn cleanup_reload_context_file(session_id: &str) {
    if let Ok(path) = crate::tool::selfdev::ReloadContext::path_for_session(session_id) {
        let _ = std::fs::remove_file(path);
    }
}

// Mock provider for testing
struct MockProvider;

#[derive(Clone)]
struct NamedMockProvider {
    name: &'static str,
    model: &'static str,
}

#[derive(Clone)]
struct RefreshSummaryProvider {
    summary: crate::provider::ModelCatalogRefreshSummary,
}

#[derive(Clone)]
struct OpenRouterSpecCaptureProvider {
    set_model_calls: StdArc<StdMutex<Vec<String>>>,
}

#[async_trait::async_trait]
impl Provider for MockProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        unimplemented!("Mock provider")
    }

    fn name(&self) -> &str {
        "mock"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(MockProvider)
    }
}

#[async_trait::async_trait]
impl Provider for NamedMockProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        unimplemented!("NamedMockProvider")
    }

    fn name(&self) -> &str {
        self.name
    }

    fn model(&self) -> String {
        self.model.to_string()
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

#[async_trait::async_trait]
impl Provider for RefreshSummaryProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        unimplemented!("RefreshSummaryProvider")
    }

    fn name(&self) -> &str {
        "refresh-summary"
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }

    async fn refresh_model_catalog(&self) -> Result<crate::provider::ModelCatalogRefreshSummary> {
        Ok(self.summary.clone())
    }
}

#[async_trait::async_trait]
impl Provider for OpenRouterSpecCaptureProvider {
    async fn complete(
        &self,
        _messages: &[Message],
        _tools: &[crate::message::ToolDefinition],
        _system: &str,
        _resume_session_id: Option<&str>,
    ) -> Result<crate::provider::EventStream> {
        unimplemented!("OpenRouterSpecCaptureProvider")
    }

    fn name(&self) -> &str {
        "openrouter-spec-capture"
    }

    fn model(&self) -> String {
        "gpt-5.4".to_string()
    }

    fn model_routes(&self) -> Vec<crate::provider::ModelRoute> {
        vec![crate::provider::ModelRoute {
            model: "gpt-5.4".to_string(),
            provider: "OpenAI".to_string(),
            api_method: "openrouter".to_string(),
            available: true,
            detail: "cached route".to_string(),
            usage: None,
            cheapness: None,
        }]
    }

    fn available_providers_for_model(&self, model: &str) -> Vec<String> {
        if model == "gpt-5.4" || model == "openai/gpt-5.4" {
            vec!["auto".to_string(), "OpenAI".to_string()]
        } else {
            Vec::new()
        }
    }

    fn available_efforts(&self) -> Vec<&'static str> {
        vec!["high"]
    }

    fn reasoning_effort(&self) -> Option<String> {
        Some("high".to_string())
    }

    fn set_reasoning_effort(&self, _effort: &str) -> Result<()> {
        Ok(())
    }

    fn set_model(&self, model: &str) -> Result<()> {
        self.set_model_calls.lock().unwrap().push(model.to_string());
        Ok(())
    }

    fn fork(&self) -> Arc<dyn Provider> {
        Arc::new(self.clone())
    }
}

pub(crate) fn create_test_app() -> App {
    ensure_test_jcode_home_if_unset();
    clear_persisted_test_ui_state();
    // `clear_test_render_state_for_tests` wipes process-global render state
    // (flicker history, layout snapshots, copy targets) and internally takes
    // the shared render-state lock unless this thread already holds it. Do
    // not take `render_state_test_lock()` explicitly here: the mutex is not
    // reentrant, so tests that hold the lock and then build an app (e.g. the
    // pinned-todo-band render test) would self-deadlock, which hung the CI
    // TUI test step at its 35-minute job timeout.
    crate::tui::ui::clear_test_render_state_for_tests();

    let provider: Arc<dyn Provider> = Arc::new(MockProvider);
    // Keep background-task semantics without allocating a host-sized worker
    // pool per fixture (hosted machines can expose dozens of CPU cores).
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let registry = rt.block_on(crate::tool::Registry::new(provider.clone()));
    let mut app = App::new_for_test_harness(provider, registry);
    app.queue_mode = false;
    app.diff_mode = crate::config::DiffDisplayMode::Inline;
    app
}

fn create_named_provider_test_app(name: &'static str, model: &'static str) -> App {
    ensure_test_jcode_home_if_unset();
    clear_persisted_test_ui_state();
    crate::tui::ui::clear_test_render_state_for_tests();

    let provider: Arc<dyn Provider> = Arc::new(NamedMockProvider { name, model });
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let registry = rt.block_on(crate::tool::Registry::new(provider.clone()));
    let mut app = App::new_for_test_harness(provider, registry);
    app.queue_mode = false;
    app.diff_mode = crate::config::DiffDisplayMode::Inline;
    app
}

fn wait_for_model_picker_load(app: &mut App) {
    let start = Instant::now();
    while app.pending_model_picker_load.is_some() {
        app.poll_model_picker_load();
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "timed out waiting for async model picker load"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn create_refresh_summary_test_app(summary: crate::provider::ModelCatalogRefreshSummary) -> App {
    ensure_test_jcode_home_if_unset();
    clear_persisted_test_ui_state();
    crate::tui::ui::clear_test_render_state_for_tests();

    let provider: Arc<dyn Provider> = Arc::new(RefreshSummaryProvider { summary });
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let registry = rt.block_on(crate::tool::Registry::new(provider.clone()));
    let mut app = App::new_for_test_harness(provider, registry);
    app.queue_mode = false;
    app.diff_mode = crate::config::DiffDisplayMode::Inline;
    app
}

fn create_openrouter_spec_capture_test_app() -> (App, StdArc<StdMutex<Vec<String>>>) {
    ensure_test_jcode_home_if_unset();
    clear_persisted_test_ui_state();
    crate::tui::ui::clear_test_render_state_for_tests();

    let set_model_calls = StdArc::new(StdMutex::new(Vec::new()));
    let provider: Arc<dyn Provider> = Arc::new(OpenRouterSpecCaptureProvider {
        set_model_calls: set_model_calls.clone(),
    });
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let registry = rt.block_on(crate::tool::Registry::new(provider.clone()));
    let mut app = App::new_for_test_harness(provider, registry);
    app.queue_mode = false;
    app.diff_mode = crate::config::DiffDisplayMode::Inline;
    (app, set_model_calls)
}

#[test]
fn local_add_provider_message_does_not_retain_local_provider_copy() {
    let mut app = create_test_app();
    app.add_provider_message(Message::user("hello"));
    assert!(app.messages.is_empty());
}

#[test]
fn remote_add_provider_message_retains_remote_provider_copy() {
    let mut app = create_test_app();
    app.is_remote = true;
    app.ensure_provider_messages_hydrated();
    let before = app.messages.len();
    app.add_provider_message(Message::user("hello"));
    assert_eq!(app.messages.len(), before + 1);
}

#[test]
fn debug_memory_profile_includes_app_owned_summary_for_large_client_state() {
    let mut app = create_test_app();
    app.remote_side_pane_images
        .push(crate::session::RenderedImage {
            history_message_index: None,
            media_type: "image/png".to_string(),
            data: "x".repeat(32 * 1024),
            label: Some("preview.png".to_string()),
            source: crate::session::RenderedImageSource::UserInput,
            anchor: None,
        });
    app.observe_page_markdown = "# observe\n".repeat(256);
    app.input_undo_stack.push(crate::tui::app::InputUndoEntry {
        input: "draft ".repeat(256),
        cursor_pos: 12,
        file_chips: Vec::new(),
    });

    let profile = app.debug_memory_profile();
    let app_owned = &profile["app_owned"];
    let summary = &profile["summary"];

    assert!(app_owned.is_object());
    assert!(summary.is_object());
    assert!(
        app_owned["images_and_views"]["remote_side_pane_images_bytes"]
            .as_u64()
            .unwrap_or(0)
            >= 32 * 1024
    );
    assert!(
        app_owned["input_history"]["undo_stack_bytes"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );
    assert!(
        summary["total_app_owned_estimate_bytes"]
            .as_u64()
            .unwrap_or(0)
            > 0
    );
    assert!(
        !summary["top_buckets"]
            .as_array()
            .unwrap_or(&Vec::new())
            .is_empty()
    );
}

#[test]
fn debug_state_exposes_pending_interrupt_lifecycle() {
    let mut app = create_test_app();
    app.is_processing = true;
    app.current_message_id = Some(88);
    app.pending_soft_interrupts = vec!["correction".to_string()];
    app.pending_soft_interrupt_requests = vec![(89, "correction".to_string())];
    app.pending_queued_dispatch = true;
    app.remote_session_id = Some("session_test".to_string());

    let state: serde_json::Value =
        serde_json::from_str(&app.handle_debug_command("state")).unwrap();
    assert_eq!(state["processing"], true);
    assert_eq!(state["current_message_id"], 88);
    assert_eq!(state["pending_soft_interrupts"], 1);
    assert_eq!(state["pending_soft_interrupt_requests"], 1);
    assert_eq!(state["pending_queued_dispatch"], true);
    assert_eq!(state["remote_session_id"], "session_test");
    assert!(state["processing_status"].is_string());
}

fn test_side_panel_snapshot(page_id: &str, title: &str) -> crate::side_panel::SidePanelSnapshot {
    crate::side_panel::SidePanelSnapshot {
        focus_revision: 0,
        focused_page_id: Some(page_id.to_string()),
        pages: vec![crate::side_panel::SidePanelPage {
            id: page_id.to_string(),
            title: title.to_string(),
            file_path: format!("/tmp/{page_id}.md"),
            format: crate::side_panel::SidePanelPageFormat::Markdown,
            pdf_data: None,
            source: crate::side_panel::SidePanelPageSource::Managed,
            content: format!("# {title}"),
            updated_at_ms: 1,
        }],
    }
}

/// Point `JCODE_HOME` at a per-process scratch directory if nothing set one.
///
/// This runs from `create_test_app`, so roughly 570 tests call it, and it
/// mutates a process-global that Rust's parallel test threads all share. Tests
/// that scope their own `JCODE_HOME` restore it by *removing* the variable, so
/// without serialization this function would observe the gap and repoint
/// `JCODE_HOME` at the shared scratch home while that test was still running.
/// That is the race behind jcode-tui's intermittent failures in unrelated
/// ambient, header, and model-picker tests, which all read files under
/// `JCODE_HOME` mid-assertion.
///
/// Taking the same lock those tests use makes the check-then-set atomic with
/// respect to them. The lock is released on return, which is correct: it only
/// needs to cover this read-modify-write, not the caller's whole test.
///
/// The lock is acquired with `try_lock`, never blocking: tests like
/// `with_temp_jcode_home` hold this same non-reentrant mutex for their whole
/// body and may call `create_*_test_app` inside it, so a blocking lock here
/// self-deadlocks (this hung CI's TUI test step at the job timeout). When
/// `try_lock` fails because this thread holds the lock, the caller's own
/// exclusion already covers the transition; a cross-thread `try_lock` miss
/// falls back to the pre-serialization benign race for that one call.
/// The shared per-process test home that `create_test_app` installs when no
/// test has scoped its own `JCODE_HOME`.
fn shared_test_jcode_home() -> &'static std::path::Path {
    static TEST_HOME: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    TEST_HOME.get_or_init(|| {
        let path = std::env::temp_dir().join(format!("jcode-test-home-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&path);
        path
    })
}

fn ensure_test_jcode_home_if_unset() {
    if jcode_env::var_os("JCODE_HOME").is_some() {
        return;
    }

    // Serialize the unset -> set transition against tests that scope their
    // own JCODE_HOME under `lock_test_env`. The mutex is not reentrant and
    // several tests hold it while calling `create_test_app` (e.g. the
    // pinned-todo-band test), so a blocking `lock_test_env()` here would
    // self-deadlock whenever a preceding test removed JCODE_HOME on drop.
    // `try_lock` keeps the serialization when the lock is free and degrades
    // to the caller's own exclusion when this thread already holds it: if
    // try_lock fails because *we* hold the lock, no other thread can race
    // this read-modify-write anyway.
    let _env_lock = crate::storage::test_env_lock().try_lock();

    if jcode_env::var_os("JCODE_HOME").is_some() {
        return;
    }

    crate::env::set_var("JCODE_HOME", shared_test_jcode_home());
}

fn clear_persisted_test_ui_state() {
    // Only wipe ambient files in the *shared* per-process test home, and only
    // while `JCODE_HOME` still points at it. `create_test_app` runs from ~800
    // sites without the env lock, so following whatever `JCODE_HOME` happens
    // to be set to deleted the ambient queue of a concurrently running test
    // that scoped its own temporary home (#1142). A scoped home starts from an
    // empty tempdir and has no stale ambient state to clear anyway.
    let home_is_shared = jcode_env::var_os("JCODE_HOME")
        .is_some_and(|home| std::path::Path::new(&home) == shared_test_jcode_home());
    if home_is_shared {
        let ambient_dir = shared_test_jcode_home().join("ambient");
        let _ = std::fs::remove_file(ambient_dir.join("queue.json"));
        let _ = std::fs::remove_file(ambient_dir.join("state.json"));
        let _ = std::fs::remove_file(ambient_dir.join("directives.json"));
        let _ = std::fs::remove_file(ambient_dir.join("visible_cycle.json"));
        // A remote-mode test that handled AvailableModelsUpdated persisted
        // its mock catalog (e.g. Copilot claude-opus-4.6) into the shared
        // home. Any later test whose picker hydrates the cache (empty
        // remote_model_options + is_remote) then preselects those ghost
        // models instead of its own configured ones. The cache is ambient
        // per-run state, so drop it alongside the other ambient files. No
        // test hydrates across app instances from this home.
        let _ = std::fs::remove_file(
            shared_test_jcode_home()
                .join("config")
                .join("jcode")
                .join("remote_model_catalog_cache.json"),
        );
    }
    crate::tui::app::helpers::clear_ambient_info_cache_for_tests();
    crate::auth::AuthStatus::invalidate_cache();
}

struct EnvRestoreGuard(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl EnvRestoreGuard {
    fn capture(keys: impl IntoIterator<Item = &'static str>) -> Self {
        Self(
            keys.into_iter()
                .map(|key| (key, jcode_env::var_os(key)))
                .collect(),
        )
    }

    fn set(key: &'static str, value: impl AsRef<std::ffi::OsStr>) -> Self {
        let guard = Self::capture([key]);
        crate::env::set_var(key, value);
        guard
    }
}

impl Drop for EnvRestoreGuard {
    fn drop(&mut self) {
        for (key, value) in self.0.drain(..) {
            if let Some(value) = value {
                crate::env::set_var(key, value);
            } else {
                crate::env::remove_var(key);
            }
        }
    }
}

fn with_temp_jcode_home<T>(f: impl FnOnce() -> T) -> T {
    let _guard = crate::storage::lock_test_env();
    let _provider_env = ProviderEnvGuard::clear();
    let temp = tempfile::tempdir().expect("tempdir");
    // The ambient named-profile / OpenRouter runtime env is process-global
    // and other tests mutate it, so a verdict would depend on which tests ran
    // before it and on the dev machine's shell. Guard and clear it here.
    // Named-profile and openrouter env decides which providers count as
    // configured. On daemon shells these can be exported globally, and a
    // leaked profile flips openai-compatible models onto the profile
    // route before copilot fallback, breaking copilot picker tests the
    // same way auth_tests guard their OPENAI_COMPAT family.
    let _env_guard = EnvRestoreGuard::capture([
        "JCODE_HOME",
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_PROVIDER_PROFILE_ACTIVE",
        "JCODE_PROVIDER_PROFILE_NAME",
        "JCODE_OPENROUTER_API_BASE",
        "JCODE_OPENROUTER_API_KEY_NAME",
        "JCODE_OPENROUTER_ENV_FILE",
        "JCODE_OPENROUTER_CACHE_NAMESPACE",
        "JCODE_OPENROUTER_PROVIDER_FEATURES",
        "JCODE_OPENROUTER_TRANSPORT_STATE",
        "JCODE_OPENROUTER_ALLOW_NO_AUTH",
        "JCODE_OPENROUTER_PROVIDER",
        "JCODE_OPENROUTER_NO_FALLBACK",
        "JCODE_OPENROUTER_STATIC_MODELS",
        "JCODE_API_BASE",
        "JCODE_API_KEY",
    ]);
    crate::env::set_var("JCODE_HOME", temp.path());
    for key in [
        "JCODE_NAMED_PROVIDER_PROFILE",
        "JCODE_PROVIDER_PROFILE_ACTIVE",
        "JCODE_PROVIDER_PROFILE_NAME",
        "JCODE_OPENROUTER_API_BASE",
        "JCODE_OPENROUTER_API_KEY_NAME",
        "JCODE_OPENROUTER_ENV_FILE",
        "JCODE_OPENROUTER_CACHE_NAMESPACE",
        "JCODE_OPENROUTER_PROVIDER_FEATURES",
        "JCODE_OPENROUTER_TRANSPORT_STATE",
        "JCODE_OPENROUTER_ALLOW_NO_AUTH",
        "JCODE_OPENROUTER_PROVIDER",
        "JCODE_OPENROUTER_NO_FALLBACK",
        "JCODE_OPENROUTER_STATIC_MODELS",
        "JCODE_API_BASE",
        "JCODE_API_KEY",
    ] {
        crate::env::remove_var(key);
    }
    // Preserve inherited telemetry opt-out env. In this crate telemetry-core is
    // a dependency, so cfg(test) does not stub its HTTP delivery path; inherited
    // opt-out must keep blocking delivery for tests that exercise onboarding.
    crate::auth::claude::set_active_account_override(None);
    crate::auth::codex::set_active_account_override(None);
    crate::auth::AuthStatus::invalidate_cache();
    // The config cache is keyed by content, not by home, so a config written
    // under the previous home would otherwise be read inside this one.
    crate::config::invalidate_config_cache();
    clear_persisted_test_ui_state();

    let result = f();

    crate::auth::claude::set_active_account_override(None);
    crate::auth::codex::set_active_account_override(None);
    crate::auth::AuthStatus::invalidate_cache();
    crate::tui::app::helpers::clear_ambient_info_cache_for_tests();
    // Drop any config loaded from the temp home so it cannot leak into the next
    // test, which is process-global state shared across this suite.
    crate::config::invalidate_config_cache();
    result
}

/// Removes the named-provider-profile runtime env vars for the duration of
/// the guard and restores them on drop.
///
/// When a named `[providers.<name>]` profile is active
/// (`JCODE_NAMED_PROVIDER_PROFILE` set, e.g. inherited by the test process from
/// a session launched with `--provider-profile`),
/// `openai_compatible_profile_is_configured` reports every built-in
/// OpenAI-compatible profile as configured, so their static model lists claim
/// models that should otherwise fall through to a Copilot route. Model-picker
/// tests that assert Copilot fallback routing must scrub these vars.
struct NamedProfileEnvGuard {
    saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl NamedProfileEnvGuard {
    fn new() -> Self {
        let keys = [
            "JCODE_NAMED_PROVIDER_PROFILE",
            "JCODE_PROVIDER_PROFILE_ACTIVE",
            "JCODE_PROVIDER_PROFILE_NAME",
            "JCODE_OPENROUTER_ALLOW_NO_AUTH",
            "JCODE_OPENROUTER_API_KEY_NAME",
            "JCODE_OPENROUTER_ENV_FILE",
            "JCODE_OPENROUTER_CACHE_NAMESPACE",
        ];
        let saved = keys
            .iter()
            .map(|key| (*key, std::env::var_os(key)))
            .collect();
        for key in keys {
            crate::env::remove_var(key);
        }
        // Auth and config caches may hold state computed while a named
        // profile was active; drop them so the scrubbed env is observed.
        crate::auth::AuthStatus::invalidate_cache();
        crate::config::invalidate_config_cache();
        Self { saved }
    }
}

impl Drop for NamedProfileEnvGuard {
    fn drop(&mut self) {
        for (key, value) in self.saved.drain(..) {
            if let Some(value) = value {
                crate::env::set_var(key, value);
            } else {
                crate::env::remove_var(key);
            }
        }
        crate::auth::AuthStatus::invalidate_cache();
        crate::config::invalidate_config_cache();
    }
}

/// Run `f` in a hermetic `JCODE_HOME` with reasoning display pinned to
/// `current`.
///
/// The reasoning-region tests assert live-then-anchored ("current") behaviour, but
/// the *default* display mode became `Off` when `show_thinking` was defaulted off
/// for new users (166e4444f). A temp home alone therefore no longer produces the
/// mode these tests describe: it produces the new default. Pin the mode
/// explicitly so the tests exercise the behaviour they document instead of
/// silently following a config default they do not control.
fn with_reasoning_current_home<T>(f: impl FnOnce() -> T) -> T {
    with_temp_jcode_home(|| {
        crate::config::Config::set_reasoning_display(crate::config::ReasoningDisplayMode::Current)
            .expect("pin reasoning display to current for the test config");
        crate::config::invalidate_config_cache();
        f()
    })
}

fn create_jcode_repo_fixture() -> tempfile::TempDir {
    let temp = tempfile::TempDir::new().expect("temp repo");
    std::fs::create_dir_all(temp.path().join(".git")).expect("git dir");
    std::fs::write(
        temp.path().join("Cargo.toml"),
        "[package]\nname = \"jcode\"\nversion = \"0.1.0\"\n",
    )
    .expect("cargo toml");
    temp
}

fn create_real_git_repo_fixture() -> tempfile::TempDir {
    let temp = tempfile::tempdir().expect("tempdir");
    jcode_env::command("git")
        .args(["init"])
        .current_dir(temp.path())
        .output()
        .expect("git init");
    jcode_env::command("git")
        .args(["config", "user.email", "test@example.com"])
        .current_dir(temp.path())
        .output()
        .expect("git config email");
    jcode_env::command("git")
        .args(["config", "user.name", "Test User"])
        .current_dir(temp.path())
        .output()
        .expect("git config name");
    std::fs::write(temp.path().join("tracked.txt"), "before\n").expect("write tracked file");
    jcode_env::command("git")
        .args(["add", "tracked.txt"])
        .current_dir(temp.path())
        .output()
        .expect("git add");
    jcode_env::command("git")
        .args(["commit", "-m", "init"])
        .current_dir(temp.path())
        .output()
        .expect("git commit");
    temp
}

#[test]
fn test_handle_turn_error_failover_prompt_manual_mode_shows_system_notice() {
    with_temp_jcode_home(|| {
        write_test_config("[provider]\ncross_provider_failover = \"manual\"\n");
        let mut app = create_test_app();
        let prompt = crate::provider::ProviderFailoverPrompt {
            from_provider: "claude".to_string(),
            from_label: "Anthropic".to_string(),
            to_provider: "openai".to_string(),
            to_label: "OpenAI".to_string(),
            target_route: Some("openai-oauth@openai-fox:gpt-5.4".to_string()),
            reason: "OAuth usage exhausted".to_string(),
            estimated_input_chars: 48_000,
            estimated_input_tokens: 12_000,
        };

        app.handle_turn_error(failover_error_message(&prompt));

        let last = app.display_messages.last().expect("display message");
        assert_eq!(last.role, "system");
        assert!(
            last.content
                .contains("Anthropic unavailable: OAuth usage exhausted")
        );
        assert!(last.content.contains("/model"));
        assert!(!last.content.contains("cross_provider_failover"));
        assert!(last.content.lines().count() <= 2);
        assert!(app.pending_provider_failover.is_none());
    });
}

#[test]
fn test_handle_turn_error_failover_prompt_countdown_can_switch_and_retry() {
    with_temp_jcode_home(|| {
        write_test_config(
            "[provider]\ncross_provider_failover = \"countdown\"\nexhausted_usage_immediate_failover = false\n",
        );
        let (mut app, active_provider) = create_switchable_test_app("claude");
        let prompt = crate::provider::ProviderFailoverPrompt {
            from_provider: "claude".to_string(),
            from_label: "Anthropic".to_string(),
            to_provider: "openai".to_string(),
            to_label: "OpenAI".to_string(),
            target_route: Some("openai-oauth@openai-fox:gpt-5.4".to_string()),
            reason: "OAuth usage exhausted".to_string(),
            estimated_input_chars: 32_000,
            estimated_input_tokens: 8_000,
        };

        let before = app.display_messages.len();
        app.handle_turn_error(failover_error_message(&prompt));
        let added = &app.display_messages[before..];
        assert_eq!(added.len(), 2, "{added:?}");
        assert_eq!(added[0].role, "error");
        assert!(added[0].content.contains("OAuth usage exhausted"));
        assert_eq!(added[1].role, "system");
        assert!(added[1].content.starts_with("↪ Switching to OpenAI"));
        assert!(!added[1].content.contains('\n'));
        assert!(app.pending_provider_failover.is_some());
        assert_eq!(active_provider.lock().unwrap().as_str(), "claude");
        assert!(!app.pending_turn);
        let pending = app.pending_provider_failover.as_ref().unwrap();
        let remaining = pending.deadline.saturating_duration_since(Instant::now());
        assert!(remaining <= Duration::from_secs(3));
        assert!(remaining > Duration::from_secs(2));
        app.maybe_progress_provider_failover_countdown();
        assert_eq!(active_provider.lock().unwrap().as_str(), "claude");
        assert!(!app.pending_turn);
        assert!(
            app.display_messages
                .last()
                .unwrap()
                .content
                .contains("Esc to cancel")
        );

        if let Some(pending) = app.pending_provider_failover.as_mut() {
            pending.deadline = Instant::now() - Duration::from_secs(1);
        }
        app.maybe_progress_provider_failover_countdown();

        assert!(app.pending_provider_failover.is_none());
        assert!(app.pending_turn);
        assert_eq!(active_provider.lock().unwrap().as_str(), "openai");
        assert_eq!(app.session.model.as_deref(), Some("gpt-5.4"));
        // Cause, switch and retry collapse into one line.
        let added = &app.display_messages[before..];
        assert_eq!(added.len(), 1, "{added:?}");
        assert!(
            added[0]
                .content
                .starts_with("✓ Usage limit reached. Switched to model: gpt-5.4"),
            "{}",
            added[0].content
        );
        assert!(added[0].content.ends_with(". Retrying."));
        assert!(!added[0].content.contains('\n'));
        let last = app.display_messages.last().expect("display message");
        assert!(!last.content.contains("cross_provider_failover"));
        assert!(last.content.lines().count() <= 2);
        assert!(
            !app.display_messages
                .iter()
                .any(|message| message.content.starts_with("↪ Switching to")),
            "countdown line should be dropped once the switch happens"
        );
    });
}

#[test]
fn test_first_failure_immediate_switch_and_manual_safety() {
    for (mode, enabled, reason, immediate) in [
        ("countdown", true, "OAuth usage exhausted", true),
        ("countdown", false, "OAuth usage exhausted", false),
        ("manual", true, "OAuth usage exhausted", false),
        (
            "countdown",
            true,
            "429 rate_limit_error: This request would exceed your account's rate limit. Please try again later.",
            true,
        ),
    ] {
        with_temp_jcode_home(|| {
            write_test_config(&format!(
                "[provider]\ncross_provider_failover = \"{mode}\"\nexhausted_usage_immediate_failover = {enabled}\n"
            ));
            let (mut app, active) = create_switchable_test_app("claude");
            app.handle_turn_error(failover_error_message(
                &crate::provider::ProviderFailoverPrompt {
                    from_provider: "claude".into(),
                    from_label: "Anthropic".into(),
                    to_provider: "openai".into(),
                    to_label: "OpenAI".into(),
                    target_route: Some("openai-oauth@openai-fox:gpt-5.4".into()),
                    reason: reason.into(),
                    estimated_input_chars: 400,
                    estimated_input_tokens: 100,
                },
            ));
            assert_eq!(
                active.lock().unwrap().as_str(),
                if immediate { "openai" } else { "claude" }
            );
            assert_eq!(app.pending_turn, immediate);
            assert_eq!(
                app.pending_provider_failover.is_some(),
                !immediate && mode == "countdown"
            );
        });
    }
}

/// A new session must start with auto-poke off when the config says so, and
/// `/poke on` must still be able to turn it back on for that session (#664).
///
/// The point of the feature is that the setting survives a restart, so
/// asserting only the config value would miss the actual bug: the session
/// default was a hardcoded `true` that ignored config entirely.
#[test]
fn auto_poke_config_sets_the_session_default_and_poke_on_still_overrides() {
    with_temp_jcode_home(|| {
        let mut cfg = crate::config::Config::load();
        cfg.features.auto_poke = false;
        cfg.save().expect("save auto_poke = false");
        crate::config::invalidate_config_cache();

        let mut app = create_test_app();
        assert!(
            !app.auto_poke_incomplete_todos,
            "a new session must honour features.auto_poke = false"
        );

        // The session-scoped override must still win.
        super::commands::activate_auto_poke_local(&mut app);
        assert!(
            app.auto_poke_incomplete_todos,
            "/poke on must still re-enable auto-poke for the running session"
        );
    });
}

/// The default is unchanged for everyone who does not opt out.
#[test]
fn auto_poke_defaults_on_when_config_does_not_disable_it() {
    with_temp_jcode_home(|| {
        crate::config::invalidate_config_cache();
        let app = create_test_app();
        assert!(
            app.auto_poke_incomplete_todos,
            "auto-poke must stay on by default"
        );
    });
}
