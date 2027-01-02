//! Local interactive relay discovery. A pool is neither the ordinary local
//! daemon nor a private `run` server. Its identity is determined *after* the
//! gateway has resolved the account, never from the currently focused window.

use super::{
    SERVERLESS_GRANT_ENV, SERVERLESS_PROVIDER_ENV, SERVERLESS_RUNTIME_ENV, SERVERLESS_TENANT_ENV,
    SERVERLESS_URL_ENV, SERVERLESS_VAULT_KEYS_ENV,
};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const PREFIX: &str = "jcode-sl-";
// The relay, not the launching CLI, owns the reverse worker. A fresh launch
// needs env.status.v1 even for worker inference. Leave existing windows alone.
// A new launch must not attach to a relay unable to report a protocol bump.
const CURRENT: &[u8] = b"jcode-interactive-relay-v6";
const NATIVE_WORKER_ROUTES: &str = "desktop.worker-routes.v1";
const NATIVE_PROTOCOLS: &[&str] = &[
    jcode_serverless::gateway::CAP_NATIVE_CONTINUITY_V1,
    // A v2 relay can spend the full deadline on one stalled receipt read.
    // Let existing windows drain without routing a new launch back to it.
    "desktop.reconcile-turn.v3",
    // Long-lived older relays cannot send updated quota on a new turn.
    "desktop.account-quota.v1",
    // Old relays promote long commands into a worker-local task. A new
    // client must not silently reuse one and lose its terminal receipt.
    jcode_serverless::gateway::CAP_BASH_TERMINAL_V1,
    // Even with no local overrides, /login and /model need a relay that
    // can switch from vault inference to a worker-scoped grant.
    NATIVE_WORKER_ROUTES,
];
#[cfg(any(test, target_os = "linux"))]
const PREVIOUS: &[u8] = b"jcode-interactive-relay-v2";
pub(super) const SOCKET_ENV: &str = "JCODE_SERVERLESS_POOL_SOCKET";
pub(crate) const PROVIDER_ENV: &str = "JCODE_SERVERLESS_POOL_PROVIDER";

#[cfg(target_os = "linux")]
mod reload;
#[cfg(target_os = "linux")]
pub use reload::{select_for_reload, verify_reload_destination};

/// Reserve just the generated namespace. A secondary client that inherited
/// only JCODE_SOCKET can attach, but must never replace a dead relay with a
/// local provider on the same socket.
pub fn is_pool_path(socket: &Path) -> bool {
    socket
        .file_name()
        .and_then(|s| s.to_str())
        .and_then(|s| s.strip_prefix(PREFIX))
        .and_then(|s| s.strip_suffix(".sock"))
        .is_some_and(|key| key.len() == 32 && key.bytes().all(|b| b.is_ascii_hexdigit()))
}

pub fn selected(socket: &Path) -> bool {
    is_pool_path(socket) && jcode_env::var_os(SOCKET_ENV).as_deref() == Some(socket.as_os_str())
}

/// Worker inference uses the original CLI provider (not the literal grant
/// scope `worker`). Preserve it when another client wins a respawn race.
pub fn launch_provider(socket: &Path) -> Result<String> {
    ensure!(
        selected(socket),
        "Cannot restart this serverless daemon without its launch context. Relaunch with --serverless."
    );
    let provider = jcode_env::var(PROVIDER_ENV).context("Missing serverless launch provider")?;
    let matches = socket == pool_path(&provider)?;
    #[cfg(target_os = "linux")]
    let matches = matches || reload::handoff_path(&provider).is_ok_and(|path| path == socket);
    ensure!(
        matches,
        "Serverless launch settings changed. Relaunch with --serverless."
    );
    Ok(provider)
}

/// Move the background launch from its private fallback to the authenticated
/// socket. Never bind a local fallback at a shared serverless address.
pub fn select(provider: &str) -> Result<()> {
    select_path(provider, pool_path(provider)?)
}

fn select_path(provider: &str, path: PathBuf) -> Result<()> {
    let path = path
        .to_str()
        .context("Invalid serverless runtime directory")?;
    crate::env::remove_var("JCODE_PER_RUN_SERVER_OWNER_PID");
    crate::env::set_var(PROVIDER_ENV, provider);
    crate::env::set_var(SOCKET_ENV, path);
    crate::server::set_socket_path(path);
    Ok(())
}

// Only include process-level inputs. In particular, neither a new grant for
// the same account, a quota update, a different --model nor a different cwd
// changes the identity. Slot order matters for implicit OAuth selection.
fn pool_path(provider: &str) -> Result<PathBuf> {
    // This identifies the local relay, not the gateway's live capabilities.
    pool_path_for_relay(provider, CURRENT, NATIVE_PROTOCOLS)
}

fn worker_binding(key: &str) -> bool {
    // vars_os preserves spelling even where the provider's lookup ignores case.
    #[cfg(windows)]
    let key = &key.to_ascii_uppercase()[..];
    matches!(
        key,
        "OLLAMA_HOST"
            | "GROK_DEPLOYMENT_KEY"
            | crate::auth::grok_build::CLI_VERSION_ENV
            | "XDG_CONFIG_HOME"
            | "GH_CONFIG_DIR"
            | "JCODE_PROVIDER"
            | "JCODE_ACTIVE_PROVIDER"
            | "JCODE_INITIAL_PROVIDER_EXPLICIT"
            | "JCODE_NAMED_PROVIDER_PROFILE"
            | "JCODE_PROVIDER_PROFILE_ACTIVE"
            | "JCODE_SUBSCRIPTION_ACTIVE"
            | "JCODE_ALLOW_CODEX_LEGACY_AUTH"
            | "JCODE_CROSS_PROVIDER_FAILOVER"
            | "GEMINI_CLIENT_ID"
            | "GEMINI_CLIENT_SECRET"
            | "GOOGLE_CLOUD_PROJECT"
            | "GOOGLE_CLOUD_PROJECT_ID"
    ) || key.ends_with("_BASE_URL") // includes GROK_CLI_CHAT_PROXY_BASE_URL
        || key.ends_with("_API_BASE")
        || key.ends_with("_API_KEY")
        || key.ends_with("_TOKEN")
        || key.starts_with("AWS_") // includes AWS_BEARER_TOKEN_BEDROCK and SDK credential sources
        || key.starts_with("AZURE_") // OpenAI endpoints and Entra developer credentials
        || key.starts_with("JCODE_BEDROCK_")
        || key.starts_with("JCODE_GEMINI_")
        || key.starts_with("JCODE_ANTIGRAVITY_")
        || key.starts_with("JCODE_OPENROUTER_")
        || key.starts_with("JCODE_ANTHROPIC_")
        || key.starts_with("JCODE_OPENAI_COMPAT_")
        || (key.starts_with("JCODE_") && key.ends_with("_MODEL"))
}

fn pool_path_for_relay(
    provider: &str,
    generation: &[u8],
    native_protocols: &[&str],
) -> Result<PathBuf> {
    ensure!(
        jcode_env::var(SERVERLESS_RUNTIME_ENV).is_ok_and(|v| v == "serverless")
            && jcode_env::var(SERVERLESS_GRANT_ENV).is_ok_and(|v| !v.trim().is_empty())
            && !super::mobile_relay::read_only()
            && !super::mobile_relay::execution(),
        "Shared serverless startup requires an interactive gateway grant"
    );
    let runtime = std::path::absolute(crate::storage::runtime_dir())?;
    let home = std::path::absolute(crate::storage::jcode_dir()?)?;
    let mut hash = Sha256::new();
    let mut field = |value: &[u8]| {
        hash.update((value.len() as u64).to_le_bytes());
        hash.update(value);
    };
    // Previous relays can report an already forwarded interrupt as locally
    // cancelled. Keep existing windows attached, but never trust that verdict
    // when a new client decides whether to send a follow-up automatically.
    field(generation);
    field(runtime.as_os_str().as_encoded_bytes());
    field(home.as_os_str().as_encoded_bytes());
    field(provider.as_bytes());
    // Even a launch without flags may acquire a session/SDK ceiling later.
    // Let existing clients drain, but never reuse a scope-unaware daemon.
    field(jcode_serverless::gateway::CAP_TOOL_SCOPE_V1.as_bytes());
    let mut uses_worker = false;
    for key in [
        SERVERLESS_URL_ENV,
        SERVERLESS_TENANT_ENV,
        SERVERLESS_PROVIDER_ENV,
    ] {
        let value = jcode_env::var(key).context("Incomplete serverless launch context")?;
        ensure!(
            !value.trim().is_empty(),
            "Empty serverless launch setting: {key}"
        );
        if key == SERVERLESS_PROVIDER_ENV {
            uses_worker = value == "worker";
            if matches!(value.as_str(), "anthropic" | "openai") {
                // Linux reexec reconstructs vault-only predecessors with
                // their original protocols. Handoffs use today's bindings.
                uses_worker = native_protocols.contains(&NATIVE_WORKER_ROUTES);
                for protocol in native_protocols {
                    field(protocol.as_bytes());
                }
            }
        }
        // Only a capable relay can attach account proof to a native turn.
        // Keep older daemons running for existing connections, but never
        // reuse them on a new eligible launch. Match the exact enrollment
        // endpoint before the legacy URL normalization below.
        if key == SERVERLESS_URL_ENV
            && value == super::DEFAULT_SERVERLESS_URL
            && jcode_env::var(SERVERLESS_PROVIDER_ENV)
                .is_ok_and(|p| matches!(p.as_str(), "anthropic" | "openai"))
        {
            field(jcode_serverless::gateway::CAP_ENV_SANDBOX_V1.as_bytes());
        }
        let value = if key == SERVERLESS_URL_ENV {
            value.trim_end_matches('/')
        } else {
            &value
        };
        field(value.as_bytes());
    }
    // Tool exposure, provider profiles and worker endpoints are fixed when
    // serve starts. Do not let the first terminal silently choose them for a
    // later launch. Hash explicit overrides only, not rotating gateway grants.
    for key in [
        SERVERLESS_VAULT_KEYS_ENV,
        "JCODE_NO_AUTO_UPDATE",
        "JCODE_CLOUD_NO_UPDATE",
        "JCODE_VERSION",
        "JCODE_CHANNEL",
        "JCODE_CHECK_UPDATES",
        "JCODE_INSTALL_DIR",
        "JCODE_RELEASE_METADATA_BASE",
        "JCODE_UPDATE_RELEASE_URL",
        "JCODE_UPDATE_CHANNEL",
        "JCODE_PROVIDER_PROFILE_NAME",
        "JCODE_RUNTIME_PROVIDER",
        "JCODE_TOOLS",
        "JCODE_DISABLED_TOOLS",
        "JCODE_DISABLE_BASE_TOOLS",
        "JCODE_TOOL_PROFILE",
        "JCODE_CODEMODE",
        "JCODE_MCP_TOOLS",
        "JCODE_MCP_TOOLS_TOKEN_THRESHOLD",
        "JCODE_EXEC_WORKER",
        "JCODE_EXEC_WORKDIR",
        "JCODE_EXEC_ENV_NAME",
        "JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER",
        "JCODE_TEMP_SERVER_IDLE_SECS",
        "JCODE_TEST_SESSION",
        "TMPDIR",
        "JCODE_DEBUG_CONTROL",
        "JCODE_TRACE",
    ] {
        if let Some(value) = jcode_env::var_os(key) {
            field(key.as_bytes());
            field(value.as_encoded_bytes());
        }
    }
    if uses_worker {
        // GROK_HOME can be relative or default to HOME/USERPROFILE even
        // when JCODE_HOME is pinned. Bind the path, not rotating OAuth data.
        if let Some(path) = crate::auth::grok_build::auth_json_path() {
            field(b"GROK_HOME");
            field(std::path::absolute(path)?.as_os_str().as_encoded_bytes());
        }
        let mut overrides: Vec<_> = jcode_env::vars_os()
            .filter(|(name, _)| name.to_str().is_some_and(worker_binding))
            .collect();
        overrides.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        for (key, value) in overrides {
            field(key.as_encoded_bytes());
            field(value.as_encoded_bytes());
        }
        // --provider-profile has already installed these selectors. A name
        // like TEAM_CREDENTIAL need not follow any API-key naming convention.
        for (prefix, default_key, default_file) in [
            ("JCODE_OPENROUTER", "OPENROUTER_API_KEY", "openrouter.env"),
            ("JCODE_ANTHROPIC", "ANTHROPIC_API_KEY", "anthropic.env"),
            (
                "JCODE_OPENAI_COMPAT",
                "OPENAI_COMPAT_API_KEY",
                "openai-compatible.env",
            ),
        ] {
            if let Some((name, file)) = crate::provider_catalog::configured_api_key_source(
                &format!("{prefix}_API_KEY_NAME"),
                &format!("{prefix}_ENV_FILE"),
                default_key,
                default_file,
            ) && let Some(value) =
                crate::provider_catalog::load_env_value_from_env_or_config(&name, &file)
            {
                field(prefix.as_bytes());
                field(value.as_bytes());
            }
        }
    }
    let digest = format!("{:x}", hash.finalize());
    let filename = format!("{PREFIX}{}.sock", &digest[..32]);
    socket_in(runtime, &filename)
}

fn socket_in(dir: PathBuf, filename: &str) -> Result<PathBuf> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        builder.mode(0o700);
        // Leave room for the sibling -debug.sock on Darwin as well as Linux.
        // Keep the original runtime directory in the key even on this path.
        let safe = |dir: &Path| {
            std::fs::symlink_metadata(dir).is_ok_and(|m| {
                m.is_dir() && m.uid() == jcode_sys::geteuid() && m.mode() & 0o022 == 0
            })
        };
        if dir.join(filename).as_os_str().as_encoded_bytes().len() + "-debug".len() >= 104
            || builder.create(&dir).is_err()
            || !safe(&dir)
        {
            let dir = PathBuf::from(format!("/tmp/jcode-sl-{}", jcode_sys::geteuid()));
            builder.create(&dir)?;
            ensure!(safe(&dir), "Unsafe serverless socket directory");
            return Ok(dir.join(filename));
        }
    }
    #[cfg(not(unix))]
    builder.create(&dir)?;
    Ok(dir.join(filename))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::test_sandbox::AuthTestSandbox;
    use crate::provider::Provider;
    use crate::serverless_client::ServerlessGatewayProvider;
    use jcode_env::EnvVarGuard as Env;

    pub(super) fn context(root: &Path) -> Vec<Env> {
        vec![
            Env::set("JCODE_RUNTIME_DIR", root.join("run")),
            Env::set(SERVERLESS_RUNTIME_ENV, "serverless"),
            Env::set(SERVERLESS_TENANT_ENV, "example-tenant"),
            Env::set(SERVERLESS_GRANT_ENV, "example-grant"),
            Env::set(SERVERLESS_URL_ENV, "https://gateway.invalid/"),
            Env::set(SERVERLESS_PROVIDER_ENV, "anthropic"),
            Env::set(SERVERLESS_VAULT_KEYS_ENV, "claude:work,claude:home"),
            Env::remove(SOCKET_ENV),
            Env::remove(PROVIDER_ENV),
            Env::remove("JCODE_MOBILE_EXECUTION"),
            Env::remove("JCODE_SERVERLESS_VAULT_READ_ONLY"),
            Env::capture("JCODE_SOCKET"),
            Env::capture("JCODE_PER_RUN_SERVER_OWNER_PID"),
        ]
    }

    #[test]
    fn new_launches_leave_pre_status_relays_to_drain() -> Result<()> {
        let home = AuthTestSandbox::new()?;
        let _env = context(home.root());
        for provider in ["anthropic", "openai", "worker"] {
            let _provider = Env::set(SERVERLESS_PROVIDER_ENV, provider);
            let fresh = pool_path("auto")?;
            for generation in [b"jcode-interactive-relay-v3", b"jcode-interactive-relay-v4"] {
                let old = pool_path_for_relay("auto", generation, NATIVE_PROTOCOLS)?;
                assert_ne!(old, fresh);
                assert!(is_pool_path(&old));
            }
        }
        Ok(())
    }

    #[test]
    fn protocol_update_preferences_are_relay_local() -> Result<()> {
        let home = AuthTestSandbox::new()?;
        let _env = context(home.root());
        for key in [
            "JCODE_CLOUD_NO_UPDATE",
            "JCODE_NO_AUTO_UPDATE",
            "JCODE_VERSION",
            "JCODE_CHECK_UPDATES",
            "JCODE_UPDATE_CHANNEL",
            "JCODE_CHANNEL",
        ] {
            let _unset = Env::remove(key);
            let original = pool_path("auto")?;
            let _pin = Env::set(key, "pinned");
            assert_ne!(original, pool_path("auto")?, "{key}");
        }
        Ok(())
    }

    #[test]
    fn compatible_launches_share_across_renewals_but_not_authority_or_tool_changes() -> Result<()> {
        let home = AuthTestSandbox::new()?;
        let _env = context(home.root());
        let private = crate::server::use_per_run_socket();
        select("auto")?;
        let socket = crate::server::socket_path();
        assert!(selected(&socket));
        assert!(!selected(Path::new(&private)));
        assert!(!crate::server::is_shared_socket(&socket));
        assert!(crate::server::per_run_server_owner(&socket).is_none());
        assert_eq!(launch_provider(&socket)?, "auto");
        let name = socket.file_name().unwrap().to_str().unwrap();
        for hidden in ["example-tenant", "example-grant", "gateway.invalid", "work"] {
            assert!(!name.contains(hidden));
        }
        let _grant = Env::set(SERVERLESS_GRANT_ENV, "renewed-grant");
        let _url = Env::set(SERVERLESS_URL_ENV, "https://gateway.invalid");
        assert_eq!(pool_path("auto")?, socket);
        for (key, value) in [
            (SERVERLESS_URL_ENV, "https://other.invalid"),
            (SERVERLESS_TENANT_ENV, "different-tenant"),
            (SERVERLESS_PROVIDER_ENV, "worker"),
            (SERVERLESS_VAULT_KEYS_ENV, "claude:home,claude:work"),
            ("JCODE_HOME", "other/home"),
            ("JCODE_PROVIDER_PROFILE_NAME", "example-profile"),
            ("JCODE_TOOL_PROFILE", "example-tools"),
            ("JCODE_MCP_TOOLS_TOKEN_THRESHOLD", "99987"),
            ("JCODE_TEMP_SERVER_IDLE_SECS", "987"),
        ] {
            let _changed = Env::set(key, value);
            assert_ne!(pool_path("auto")?, socket, "{key}");
            assert!(launch_provider(&socket).is_err(), "{key}");
        }
        Ok(())
    }

    #[test]
    fn codemode_policy_is_not_inherited_from_an_existing_relay() -> Result<()> {
        let home = AuthTestSandbox::new()?;
        let _env = context(home.root());
        for provider in ["anthropic", "worker"] {
            let _provider = Env::set(SERVERLESS_PROVIDER_ENV, provider);
            let _enabled = Env::set("JCODE_CODEMODE", "1");
            let full = pool_path("auto")?;
            let _disabled = Env::set("JCODE_CODEMODE", "0");
            let limited = pool_path("auto")?;
            assert_ne!(full, limited);
            let _grant = Env::set(SERVERLESS_GRANT_ENV, "new-grant");
            assert_eq!(limited, pool_path("auto")?);
        }
        Ok(())
    }

    #[test]
    fn managed_native_launches_do_not_reuse_an_unaware_relay() -> Result<()> {
        let home = AuthTestSandbox::new()?;
        let _env = context(home.root());
        let canonical = super::super::DEFAULT_SERVERLESS_URL;
        for provider in ["anthropic", "openai", "worker"] {
            let _provider = Env::set(SERVERLESS_PROVIDER_ENV, provider);
            let _url = Env::set(SERVERLESS_URL_ENV, canonical);
            let fresh = pool_path("auto")?;
            let _renewed = Env::set(SERVERLESS_GRANT_ENV, "other-grant");
            assert_eq!(pool_path("auto")?, fresh);
            // The old relay normalized a trailing slash away. Only an
            // exact first-party native endpoint now gets the new pool key.
            let _legacy = Env::set(SERVERLESS_URL_ENV, format!("{canonical}/"));
            assert_eq!(pool_path("auto")? == fresh, provider == "worker");
        }
        Ok(())
    }

    #[test]
    fn desktop_witnesses_require_a_new_pool_even_after_the_scope_upgrade() -> Result<()> {
        let home = AuthTestSandbox::new()?;
        let _env = context(home.root());
        for url in [
            super::super::DEFAULT_SERVERLESS_URL,
            "https://gateway.invalid",
        ] {
            let _url = Env::set(SERVERLESS_URL_ENV, url);
            for provider in ["openai", "anthropic", "worker"] {
                let _provider = Env::set(SERVERLESS_PROVIDER_ENV, provider);
                // Before continuity, the relay already supported scoped tools
                // and the managed native sandbox. Neither proves receipt support.
                let continuity = jcode_serverless::gateway::CAP_NATIVE_CONTINUITY_V1;
                select("auto")?;
                let fresh = crate::server::socket_path();
                let _renewed = Env::set(SERVERLESS_GRANT_ENV, "another-grant");
                assert_eq!(launch_provider(&fresh)?, "auto");
                for protocols in [
                    &[][..],
                    &[continuity],
                    &[continuity, "desktop.stop-check.v1"],
                    &[continuity, "desktop.stop-check.v2"],
                    &[continuity, "desktop.reconcile-turn.v1"],
                    &[continuity, "desktop.reconcile-turn.v2"],
                    &[
                        continuity,
                        "desktop.reconcile-turn.v2",
                        jcode_serverless::gateway::CAP_BASH_TERMINAL_V1,
                    ],
                    &[
                        continuity,
                        "desktop.reconcile-turn.v3",
                        jcode_serverless::gateway::CAP_BASH_TERMINAL_V1,
                    ],
                    // The last vault-only desktop relay understood all
                    // previous native protocols, but not worker switches.
                    &[
                        continuity,
                        "desktop.reconcile-turn.v3",
                        "desktop.account-quota.v1",
                        jcode_serverless::gateway::CAP_BASH_TERMINAL_V1,
                    ],
                ] {
                    for generation in [PREVIOUS, CURRENT] {
                        let old = pool_path_for_relay("auto", generation, protocols)?;
                        let shared = generation == CURRENT && provider == "worker";
                        assert_eq!(old == fresh, shared);
                        let _old = Env::set(SOCKET_ENV, &old);
                        assert_eq!(launch_provider(&old).is_ok(), shared);
                    }
                }
            }
        }
        Ok(())
    }

    #[test]
    fn missing_or_noninteractive_grant_never_selects_a_pool() -> Result<()> {
        let home = AuthTestSandbox::new()?;
        let _env = context(home.root());
        let private = crate::server::use_per_run_socket();
        assert!(launch_provider(&pool_path("auto")?).is_err());
        for (key, value) in [
            (SERVERLESS_GRANT_ENV, " "),
            (SERVERLESS_RUNTIME_ENV, "local"),
            (SERVERLESS_TENANT_ENV, ""),
            ("JCODE_SERVERLESS_VAULT_READ_ONLY", "1"),
            ("JCODE_MOBILE_EXECUTION", "1"),
        ] {
            let _changed = Env::set(key, value);
            assert!(select("auto").is_err(), "{key}");
            assert_eq!(crate::server::socket_path(), Path::new(&private));
        }
        Ok(())
    }

    #[test]
    fn worker_bindings_distinguish_local_endpoints_and_provider_choices() -> Result<()> {
        let home = AuthTestSandbox::new()?;
        let _env = context(home.root());
        let _worker = Env::set(SERVERLESS_PROVIDER_ENV, "worker");
        let _host = Env::set("OLLAMA_HOST", "http://localhost:12345");
        select("ollama")?;
        let socket = crate::server::socket_path();
        assert_eq!(launch_provider(&socket)?, "ollama");
        assert_ne!(pool_path("auto")?, socket);
        let _other = Env::set("OLLAMA_HOST", "http://localhost:23456");
        assert_ne!(pool_path("ollama")?, socket);
        Ok(())
    }

    #[test]
    fn desktop_worker_bindings_are_isolated_even_on_native_launches() -> Result<()> {
        let home = AuthTestSandbox::new()?;
        let _env = context(home.root());
        let selectors = [
            ("GROK_HOME", "other-grok-home"),
            ("GROK_DEPLOYMENT_KEY", "other-deployment"),
            ("GROK_CLI_CHAT_PROXY_BASE_URL", "https://proxy.invalid"),
            ("JCODE_GROK_CLI_VERSION", "9.8.7"),
            ("OLLAMA_HOST", "http://localhost:23456"),
            ("JCODE_ACTIVE_PROVIDER", "cursor"),
            ("XAI_API_KEY", "other-key"),
            ("CURSOR_ACCESS_TOKEN", "other-token"),
            ("AWS_BEARER_TOKEN_BEDROCK", "other-bearer"),
            ("JCODE_BEDROCK_PROFILE", "other-profile"),
            ("AZURE_OPENAI_ENDPOINT", "https://azure.invalid"),
            ("AZURE_OPENAI_USE_ENTRA", "1"),
            ("JCODE_GEMINI_FORCE_OAUTH", "1"),
            ("GOOGLE_CLOUD_PROJECT", "other-project"),
        ];
        let _clear = selectors.map(|(key, _)| Env::remove(key));
        let _deployment = Env::set("GROK_DEPLOYMENT_KEY", "fixture-deployment");
        for scope in ["anthropic", "openai", "worker"] {
            let _scope = Env::set(SERVERLESS_PROVIDER_ENV, scope);
            select("auto")?;
            let socket = crate::server::socket_path();
            assert!(is_pool_path(&socket));
            let _renewed = Env::set(SERVERLESS_GRANT_ENV, "renewed-grant");
            assert_eq!(launch_provider(&socket)?, "auto");
            for (key, value) in selectors {
                let _changed = Env::set(key, value);
                assert_ne!(pool_path("auto")?, socket, "{scope}: {key}");
                assert!(launch_provider(&socket).is_err(), "{scope}: {key}");
            }
        }
        Ok(())
    }

    #[test]
    fn grok_default_auth_root_is_independent_of_jcode_home() -> Result<()> {
        let home = AuthTestSandbox::new()?;
        let _env = context(home.root());
        let _default = Env::remove("GROK_HOME");
        let _first = Env::set("HOME", home.root().join("first"));
        let first = pool_path("auto")?;
        let _second = Env::set("HOME", home.root().join("second"));
        assert_ne!(pool_path("auto")?, first);
        Ok(())
    }

    #[test]
    fn worker_profile_resolves_custom_key_names_and_process_defaults() -> Result<()> {
        let home = AuthTestSandbox::new()?;
        let _env = context(home.root());
        let _profile = Env::set("JCODE_PROVIDER_PROFILE_NAME", "team");
        let _name = Env::set("JCODE_OPENROUTER_API_KEY_NAME", "TEAM_CREDENTIAL");
        let _file = Env::set("JCODE_OPENROUTER_ENV_FILE", "team.env");
        let _model = Env::set("JCODE_OPENROUTER_MODEL", "model-one");
        let _empty = Env::remove("TEAM_CREDENTIAL");
        for scope in ["anthropic", "openai", "worker"] {
            let _scope = Env::set(SERVERLESS_PROVIDER_ENV, scope);
            home.write_env_file("team.env", "TEAM_CREDENTIAL", "fixture-one")?;
            select("openai-compatible")?;
            let socket = crate::server::socket_path();
            assert_eq!(launch_provider(&socket)?, "openai-compatible");
            {
                let _override = Env::set("TEAM_CREDENTIAL", "fixture-two");
                assert!(launch_provider(&socket).is_err());
            }
            {
                let _override = Env::set("JCODE_OPENROUTER_MODEL", "model-two");
                assert!(launch_provider(&socket).is_err());
            }
            home.write_env_file("team.env", "TEAM_CREDENTIAL", "fixture-three")?;
            assert!(launch_provider(&socket).is_err());
        }
        Ok(())
    }

    #[test]
    fn new_sessions_reselect_but_resumes_and_siblings_keep_exact_pins() -> Result<()> {
        let home = AuthTestSandbox::new()?;
        let _env = context(home.root());
        select("auto")?;
        let template = ServerlessGatewayProvider::from_env()?;
        let automatic = template.model();
        template.set_model("openai-oauth@work:gpt-future")?;
        let resumed = template.fork();
        let new = template.fork_for_new_session();
        assert_eq!(new.model(), automatic);
        new.set_model("claude-oauth@home:claude-sonnet-4-6")?;
        assert_eq!(new.oauth_account_label().as_deref(), Some("home"));
        assert_eq!(resumed.model(), "gpt-future");
        assert_eq!(resumed.oauth_account_label().as_deref(), Some("work"));
        assert_eq!(template.model(), "gpt-future");
        Ok(())
    }
}
