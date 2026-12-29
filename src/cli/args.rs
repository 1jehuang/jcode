use clap::{Parser, Subcommand};

use super::provider_init::ProviderChoice;

mod cloud_env;
pub(crate) use cloud_env::CloudEnvCommand;
mod cloud_ephemeral;
mod cloud_runtime;
mod google;
mod mcp;
pub(crate) use cloud_ephemeral::CloudEphemeralCommand;
pub(crate) use cloud_runtime::CloudRuntimeCommand;
#[allow(unused_imports)]
pub(crate) use google::{GoogleAccessTierArg, GoogleLoginArgs};
pub(crate) use mcp::McpCommand;

mod server;
#[cfg(target_os = "linux")]
pub(crate) use server::LaptopCommand;
pub(crate) use server::ServerCommand;
mod telemetry_mobile;
pub(crate) use telemetry_mobile::{MobileCommand, MobileMessagesState, TelemetryCommand};
mod value_enums;
pub(crate) use value_enums::{ProviderAuthArg, TranscriptModeArg};

pub(crate) type Args = ParsedArgs<Command>;

// The root has options but no positional arguments. For a terminal launch
// we can skip building every subcommand (including a copy of all global
// flags for each one). Keep the options and conversion in one place. A
// subcommand, help, version, or any parse error goes to the full parser.
#[derive(Subcommand)]
enum NoSubcommands {}

impl Args {
    pub(crate) fn parse_launch() -> Self {
        if std::env::args_os()
            .nth(1)
            .is_none_or(|arg| arg.as_encoded_bytes().starts_with(b"-"))
            && let Some(args) = Self::terminal_from(std::env::args_os())
        {
            return args;
        }
        Self::parse()
    }

    fn terminal_from(
        argv: impl IntoIterator<Item = impl Into<std::ffi::OsString> + Clone>,
    ) -> Option<Self> {
        use clap::{CommandFactory, FromArgMatches};
        let Ok(args) = ParsedArgs::<NoSubcommands>::command()
            .try_get_matches_from(argv)
            .and_then(|mut matches| Self::from_arg_matches_mut(&mut matches))
        else {
            // Only the full parser can diagnose subcommands or render help.
            return None;
        };
        Some(args)
    }
}

#[derive(Parser, Debug)]
#[command(name = "jcode")]
#[command(version = jcode_build_meta::version())]
#[command(about = "J-Code: A coding agent using Claude Max or ChatGPT Pro subscriptions")]
pub(crate) struct ParsedArgs<C: Subcommand> {
    /// Experimental voice conversation mode with local spoken replies
    #[arg(long, global = true)]
    pub(crate) jarvis: bool,

    /// Preserve /jarvis scope when the terminal re-execs to resume a session.
    #[arg(long, global = true, hide = true, requires = "jarvis")]
    pub(crate) jarvis_session_only: bool,

    /// Experimental continuous microphone capture with actionable-speech gating
    #[arg(long, global = true)]
    pub(crate) jarvis_always_on: bool,

    /// Opt in to passive local window metadata in Jarvis mode (no screenshots)
    #[arg(long, global = true)]
    pub(crate) jarvis_screen: bool,

    /// Initial provider to use (jcode, claude, openai, openai-api, openrouter, azure, opencode, opencode-go, zai, 302ai, baseten, conifer, cortecs, comtegra, deepseek, fpt, firmware, huggingface, moonshotai, nebius, scaleway, stackit, groq, mistral, perplexity, togetherai, deepinfra, xai, grok-build, nvidia-nim, lmstudio, ollama, chutes, cerebras, alibaba-coding-plan, openai-compatible, cursor, copilot, gemini, antigravity, google, or auto-detect). Interactive sessions can switch providers with /model.
    #[arg(short, long, default_value = "auto", global = true)]
    pub(crate) provider: ProviderChoice,

    /// Working directory for the local client process
    #[arg(short = 'C', long, global = true)]
    pub(crate) cwd: Option<String>,

    /// Working directory to send to a remote server when using --socket
    #[arg(long, global = true)]
    pub(crate) remote_working_dir: Option<String>,

    /// Run the UI locally and attach to the persistent Jcode server on this SSH host
    #[arg(long, global = true, conflicts_with = "socket", value_name = "HOST")]
    pub(crate) ssh: Option<String>,

    /// Remote Jcode executable name or literal path (requires --ssh)
    #[arg(long, global = true, requires = "ssh", value_name = "PATH")]
    pub(crate) ssh_binary: Option<String>,

    /// Remote daemon socket override, for isolated servers (requires --ssh)
    #[arg(long, global = true, requires = "ssh", value_name = "PATH")]
    pub(crate) ssh_server_socket: Option<String>,

    /// Skip the automatic update check
    #[arg(long, global = true)]
    pub(crate) no_update: bool,

    /// Auto-update when new version is available (default: true for release builds)
    #[arg(long, global = true, default_value = "true")]
    pub(crate) auto_update: bool,

    /// Log tool inputs/outputs and token usage to stderr
    #[arg(long, global = true)]
    pub(crate) trace: bool,

    /// Suppress non-error CLI/status output for scripting and wrappers
    #[arg(long, global = true)]
    pub(crate) quiet: bool,

    /// Resume a session by ID, or list sessions if no ID provided
    #[arg(long, global = true, num_args = 0..=1, default_missing_value = "")]
    pub(crate) resume: Option<String>,

    /// Internal: launched as a freshly spawned window, so skip heavy local resume bootstrap.
    #[arg(long, global = true, hide = true)]
    pub(crate) fresh_spawn: bool,

    /// Internal: canonical global hotkey that launched this process.
    #[arg(long, global = true, hide = true, value_name = "CHORD")]
    pub(crate) spawn_hotkey: Option<String>,

    /// Disable auto-detection of jcode repository and self-dev mode
    #[arg(long, global = true)]
    pub(crate) no_selfdev: bool,

    /// Rehearse first-run onboarding on launch: the real flow, as if jcode
    /// were new on this machine (same as `/onboarding-sim`).
    #[arg(long = "onboarding-sim")]
    pub(crate) onboarding_sim: bool,

    /// Launch the normal TUI, skip onboarding, then autoplay a safe simulation
    /// of receiving, downloading, installing, and restarting after an update.
    #[arg(long = "update-sim")]
    pub(crate) update_sim: bool,

    /// Custom socket path for server/client communication.
    ///
    /// Clients dial this path instead of the shared daemon socket. A headless
    /// `run` hosts its agent in-process, so nothing binds the path until a
    /// tool needs a server (today: `swarm`); the first such tool starts a
    /// temporary server here that exits with the run, leaving no daemon
    /// behind on a one-off socket.
    #[arg(long, global = true)]
    pub(crate) socket: Option<String>,

    /// Connect to the shared multi-tenant serverless runtime over HTTPS using your Jcode account (no SSH key required)
    #[arg(long, global = true)]
    pub(crate) serverless: bool,

    /// Run plain interactive sessions against the local daemon instead of the
    /// serverless runtime (default; JCODE_SERVERLESS=1 opts in)
    #[arg(long, global = true, conflicts_with = "serverless")]
    pub(crate) no_serverless: bool,

    /// Override the serverless gateway URL (default: JCODE_SERVERLESS_URL or https://runtime.jcode.sh)
    #[arg(long, global = true)]
    pub(crate) serverless_url: Option<String>,

    /// Operator/dev mode: tunnel to a serverless runtime over SSH instead of HTTPS auth exchange
    #[arg(long, global = true)]
    pub(crate) serverless_host: Option<String>,

    /// Enable debug socket (broadcasts all TUI state changes)
    #[arg(long, global = true)]
    pub(crate) debug_socket: bool,

    /// Model to use (e.g., claude-opus-4-6, gpt-5.5)
    #[arg(short, long, global = true)]
    pub(crate) model: Option<String>,

    /// Named provider profile from [providers.<name>] in config.toml.
    /// Implies --provider openai-compatible for OpenAI-compatible profiles.
    #[arg(long, global = true)]
    pub(crate) provider_profile: Option<String>,

    /// Tool profile to expose to the model: full, minimal/lite, or none.
    #[arg(long, global = true)]
    pub(crate) tool_profile: Option<String>,

    /// Comma-separated explicit allow-list of tools to expose, e.g. bash,read,write,apply_patch. Use '*' or 'all' for the unrestricted full toolset.
    #[arg(long, global = true)]
    pub(crate) tools: Option<String>,

    /// Comma-separated list of tools to hide after applying the selected profile.
    #[arg(long, global = true)]
    pub(crate) disabled_tools: Option<String>,

    /// Hide all built-in tools unless --tools or [tools].enabled opts tools back in.
    #[arg(long, global = true)]
    pub(crate) disable_base_tools: bool,

    /// MCP tool exposure mode: auto, eager, deferred, or on-demand.
    #[arg(long, global = true, value_parser = ["auto", "eager", "deferred", "on-demand"])]
    pub(crate) mcp_tools: Option<String>,

    /// Token estimate at which --mcp-tools=auto switches to deferred exposure.
    #[arg(long, global = true, value_name = "TOKENS")]
    pub(crate) mcp_tools_token_threshold: Option<usize>,

    #[command(subcommand)]
    pub(crate) command: Option<C>,
}

#[derive(Subcommand, Debug)]
pub(crate) enum Command {
    /// List configured MCP servers or manage remote-server OAuth credentials
    Mcp {
        #[command(subcommand)]
        action: McpCommand,
    },

    /// Start the agent server (background daemon)
    Serve {
        /// Internal: mark this server as temporary so it can self-clean when its owner exits.
        #[arg(long, hide = true)]
        temporary_server: bool,

        /// Internal: owning process pid for a temporary server.
        #[arg(long, hide = true)]
        owner_pid: Option<u32>,

        /// Internal: idle shutdown timeout in seconds for a temporary server.
        #[arg(long, hide = true)]
        temp_idle_timeout_secs: Option<u64>,

        /// Stable display name for this server in connected clients and session pickers.
        ///
        /// Useful for long-lived remote runtimes, e.g. `fabian`, `john`, or
        /// `mount-cloud-fabian`. Unsafe characters are normalized before use.
        #[arg(long)]
        server_name: Option<String>,
    },

    /// Run as an Agent Client Protocol (ACP) adapter backed by the Jcode daemon
    Acp,

    /// Manage the background server daemon (e.g. `jcode server stop`).
    Server {
        #[command(subcommand)]
        action: ServerCommand,
    },

    /// Connect to a running server
    Connect,

    /// Run a single message and exit
    Run {
        /// Set the reasoning effort for this run (overrides a resumed session)
        #[arg(long, visible_alias = "reasoning-effort", value_name = "LEVEL")]
        effort: Option<String>,

        /// Emit a machine-readable JSON result instead of streaming text
        #[arg(long, conflicts_with = "ndjson")]
        json: bool,

        /// Emit newline-delimited JSON events while the response streams
        #[arg(long, conflicts_with = "json")]
        ndjson: bool,

        /// Attach a local video for a video-capable model (repeatable, 16 MiB per file)
        #[arg(long, value_name = "PATH")]
        video: Vec<std::path::PathBuf>,

        /// The message to send
        message: String,
    },

    /// Login to a provider via OAuth, API key, or local credentials
    Login {
        /// Provider to log in to. Equivalent to --provider for this command, e.g. `jcode login google`.
        // Distinct clap id: the global `--provider` flag also has id "provider";
        // sharing the id makes clap drop the flag inside `login` (so
        // `jcode login --provider x` errors) and propagate the global default
        // into this positional.
        #[arg(value_enum, id = "login_provider", value_name = "PROVIDER")]
        provider: Option<ProviderChoice>,

        /// Account label for multi-account support (stored labels are auto-numbered)
        #[arg(long, short = 'a')]
        account: Option<String>,

        /// Do not open a local browser. Show a login QR for another device (useful over SSH).
        #[arg(long, alias = "headless")]
        no_browser: bool,

        /// Print a script-friendly auth URL and persist temporary login state for later completion.
        #[arg(long, conflicts_with_all = ["callback_url", "auth_code"])]
        print_auth_url: bool,

        /// Complete a previously printed auth flow using a full callback URL or query string.
        #[arg(long, conflicts_with = "auth_code")]
        callback_url: Option<String>,

        /// Complete a previously printed auth flow using a provider-issued authorization code.
        #[arg(long, conflicts_with = "callback_url")]
        auth_code: Option<String>,

        /// Emit machine-readable JSON for script-friendly login flows.
        #[arg(long)]
        json: bool,

        /// Resume a pending scriptable login flow that does not require callback/code input.
        #[arg(long, conflicts_with_all = ["print_auth_url", "callback_url", "auth_code"])]
        complete: bool,

        /// Isolate temporary login state using 1-64 ASCII letters, digits, underscores or hyphens.
        #[arg(long, value_parser = super::login::parse_login_flow_id)]
        flow_id: Option<String>,

        /// Cancel only this provider's pending flow. Does not remove saved credentials.
        #[arg(long, requires = "flow_id", conflicts_with_all = ["print_auth_url", "callback_url", "auth_code", "complete", "account", "api_base", "api_key", "api_key_env"])]
        cancel: bool,

        /// Save credentials without running the post-login live provider validation.
        /// Useful for offline setup, CI, or when entering credentials before network access is available.
        #[arg(long)]
        no_validate: bool,

        /// OpenAI only: sign in by entering a short code at auth.openai.com/codex/device
        /// instead of a localhost callback. Suited to remote and cloud machines.
        #[arg(long, conflicts_with_all = ["callback_url", "auth_code"])]
        device_code: bool,

        #[command(flatten)]
        google: GoogleLoginArgs,

        /// API base / endpoint URL (OpenAI-compatible profiles, Azure endpoint).
        #[arg(long)]
        api_base: Option<String>,

        /// API key for any API-key provider. Use `-` to read it from stdin.
        /// If omitted, jcode prompts securely when needed.
        #[arg(long)]
        api_key: Option<String>,

        /// Read the API key from this environment variable (keeps secrets out of argv).
        /// For openai-compatible, also records which variable to use at runtime.
        #[arg(long)]
        api_key_env: Option<String>,

        /// AWS region for Bedrock (default us-east-2).
        #[arg(long)]
        region: Option<String>,
    },

    /// Log in to and manage your Jcode account
    Account {
        #[command(subcommand)]
        action: AccountCommand,
    },

    /// Sync session transcripts to your Jcode account for the iOS app
    Mobile {
        #[command(subcommand)]
        action: MobileCommand,
    },

    /// Run in simple REPL mode (no TUI)
    Repl,

    /// Update jcode to the latest version
    Update {
        /// Persist an update channel (stable permits returning from prerelease/preview).
        #[arg(long, value_parser = ["preview", "prerelease", "stable"])]
        channel: Option<String>,

        /// Switch to prerelease builds, install the latest prerelease, and live-reload running sessions.
        #[arg(long, alias = "preview", conflicts_with_all = ["channel", "stable"])]
        prerelease: bool,

        /// Switch back to stable releases, install the latest stable release, and live-reload running sessions.
        #[arg(long, conflicts_with_all = ["channel", "prerelease"])]
        stable: bool,

        /// Only persist the selected update channel without checking, downloading, or reloading.
        #[arg(long, hide = true)]
        set_channel_only: bool,
    },

    /// Show build/version information in human or JSON form
    Version {
        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Show usage limits for connected providers
    Usage {
        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Inspect or change usage telemetry settings
    #[command(subcommand)]
    Telemetry(TelemetryCommand),

    /// Self-development mode: run as a canary session on the shared server
    #[command(alias = "selfdev")]
    SelfDev {
        /// Build and test a new canary version before launching
        #[arg(long)]
        build: bool,
    },

    /// Debug socket CLI - interact with running jcode server
    Debug {
        /// Debug command to run (list, start, sessions, create_session, message, tool, state, history, etc.)
        #[arg(default_value = "help")]
        command: String,

        /// Optional argument for the command
        #[arg(default_value = "")]
        arg: String,

        /// Target a specific session by ID
        #[arg(short = 'S', long)]
        session: Option<String>,

        /// Connect to specific server socket path
        #[arg(short = 's', long)]
        socket: Option<String>,

        /// Wait for response to complete (for message command)
        #[arg(short, long)]
        wait: bool,
    },

    /// Authentication status and validation helpers
    #[command(subcommand)]
    Auth(AuthCommand),

    /// Provider discovery and selection helpers
    #[command(subcommand)]
    Provider(ProviderCommand),

    /// Memory management commands
    #[command(subcommand)]
    Memory(MemoryCommand),

    /// Skill lifecycle commands
    #[command(subcommand)]
    Skill(SkillCommand),

    /// Code design ontology bridge helpers
    #[command(subcommand)]
    Code(CodeCommand),

    /// Session management commands
    #[command(subcommand)]
    Session(SessionCommand),

    /// Ambient mode management
    #[command(subcommand)]
    Ambient(AmbientCommand),

    /// Optional Jcode Cloud/Jade integration commands
    #[command(subcommand)]
    Cloud(CloudCommand),

    /// Generate a pairing code for iOS/web client
    Pair {
        /// List paired devices instead of generating a code
        #[arg(long)]
        list: bool,

        /// Revoke a paired device by name or ID
        #[arg(long)]
        revoke: Option<String>,
    },

    /// Review and respond to pending ambient permission requests
    Permissions,

    /// Inject externally transcribed text into the active Jcode TUI
    Transcript {
        /// Transcript text. If omitted, reads from stdin.
        text: Option<String>,

        /// How to apply the transcript inside Jcode
        #[arg(long, value_enum, default_value = "send")]
        mode: TranscriptModeArg,

        /// Target a specific live session instead of the active TUI
        #[arg(short = 'S', long)]
        session: Option<String>,
    },

    /// Run the desktop companion: opens URLs and terminals, global voice and
    /// the lid override for the shared server, in this login session
    Companion {
        /// Report whether a companion is running and exit
        #[arg(long)]
        status: bool,

        /// Do not run the global push-to-talk listener
        #[arg(long)]
        no_voice: bool,

        /// Do not show the live waveform in the focused Jcode CLI
        #[arg(long)]
        no_voice_waveform: bool,

        /// Do not show desktop notifications for push-to-talk
        #[arg(long)]
        no_voice_notifications: bool,

        /// Do not use the Fn key as push-to-talk for always-on Jarvis
        #[arg(long)]
        no_jarvis_fn_key: bool,

        /// Do not open an always-on Jarvis when Fn is held and none is running
        #[arg(long)]
        no_jarvis_fn_launch: bool,

        /// Do not handle open/reveal requests (clients open locally)
        #[arg(long)]
        no_open: bool,

        /// Do not open terminal windows (clients launch locally)
        #[arg(long)]
        no_spawn_terminal: bool,

        /// Do not apply the lid-close override (macOS/Windows)
        #[arg(long)]
        no_lid: bool,

        /// Do not auto-update the browser bridge
        #[arg(long)]
        no_browser_updates: bool,
    },

    /// Run configured dictation: send to last-focused jcode client or type raw text
    Dictate {
        /// Type the transcript into the focused app instead of sending to jcode
        #[arg(long)]
        r#type: bool,
    },

    /// Set up the platform global hotkey to launch jcode
    SetupHotkey {
        /// Internal: run as the macOS hotkey listener process.
        #[arg(long, hide = true)]
        listen_macos_hotkey: bool,

        /// Internal: show a rate-limited shortcut reminder from a CLI SessionStart hook.
        #[arg(long, hide = true, value_name = "CLI")]
        notify_cli_launch: Option<String>,

        /// Internal: run as the Windows hotkey listener process.
        #[arg(long, hide = true)]
        listen_windows_hotkey: bool,

        /// Remove the installed platform global hotkey listener.
        #[arg(long)]
        uninstall: bool,
    },

    /// Install platform launcher integration (Windows shortcut; macOS notification helper)
    SetupLauncher,

    /// Browser automation setup and status
    Browser {
        /// Action (setup, status, detect)
        #[arg(default_value = "setup")]
        action: String,

        /// Browser to target: auto (default: detect your browser), firefox,
        /// chrome, chromium, edge, brave, or safari
        browser: Option<String>,
    },

    /// Replay a saved session in the TUI
    Replay {
        /// Session ID, name, or path to session JSON file
        session: String,

        /// Replay related swarm sessions together in a synchronized multi-pane view
        #[arg(long)]
        swarm: bool,

        /// Export timeline as JSON instead of playing
        #[arg(long)]
        export: bool,

        /// Playback speed multiplier (default: 1.0)
        #[arg(long, default_value = "1.0")]
        speed: f64,

        /// Path to an edited timeline JSON file (overrides session timing)
        #[arg(long)]
        timeline: Option<String>,

        /// Auto-edit timeline: compress tool call wait times and gaps between prompts
        #[arg(long)]
        auto_edit: bool,

        /// Export as video file (auto-generates name if no path given)
        #[arg(long, default_missing_value = "auto", num_args = 0..=1)]
        video: Option<String>,

        /// Video width in columns (default: 120)
        #[arg(long, default_value = "120")]
        cols: u16,

        /// Video height in rows (default: 40)
        #[arg(long, default_value = "40")]
        rows: u16,

        /// Video frames per second (default: 60)
        #[arg(long, default_value = "60")]
        fps: u32,

        /// Force centered layout (overrides config)
        #[arg(long, conflicts_with = "no_centered")]
        centered: bool,

        /// Force left-aligned (non-centered) layout (overrides config)
        #[arg(long, conflicts_with = "centered")]
        no_centered: bool,
    },

    /// Model management commands
    #[command(subcommand)]
    Model(ModelCommand),

    /// Show live verification coverage. With no provider/model, prints the full coverage summary.
    #[command(name = "provider-test-coverage", alias = "model-status")]
    ProviderTestCoverage {
        /// Provider to look up. Omit provider and model to print the full coverage summary.
        #[arg(value_name = "PROVIDER")]
        provider_query: Option<String>,

        /// Model to look up. Defaults to the global --model value only when PROVIDER is supplied.
        #[arg(value_name = "MODEL")]
        model_query: Option<String>,

        /// Read coverage from this JSON file instead of the default live-test coverage ledger
        #[arg(long)]
        coverage_file: Option<String>,

        /// Maximum provider/model pairs to list in the full summary (0 = show all)
        #[arg(long, default_value_t = 0)]
        coverage_limit: usize,
    },

    /// Diagnose why a provider/model or the model picker is broken by walking the
    /// strict end-to-end checkpoints (catalog, picker, model-switch, chat, streaming, tools).
    #[command(name = "provider-doctor", alias = "provider-strict-e2e")]
    ProviderDoctor {
        /// OpenAI-compatible provider id to diagnose (e.g. cerebras, fpt, nvidia-nim)
        #[arg(id = "doctor_provider", value_name = "PROVIDER")]
        provider: String,

        /// How much to exercise: offline (no key/no spend), catalog (key, ~no spend),
        /// or full (key, spends balance: chat + streaming + tools).
        #[arg(long, value_name = "TIER", default_value = "catalog")]
        tier: String,

        /// Emit the report as JSON for scripting
        #[arg(long)]
        json: bool,
    },

    /// Test authentication end-to-end: login (optional), credential probe, refresh, and provider smoke
    AuthTest {
        /// Run the provider login flow before validation (interactive/browser-based)
        #[arg(long)]
        login: bool,

        /// Test all currently configured supported auth providers instead of just --provider
        #[arg(long)]
        all_configured: bool,

        /// Skip the provider runtime smoke prompt
        #[arg(long)]
        no_smoke: bool,

        /// Skip the tool-enabled runtime smoke prompt (the same request path used during normal chat)
        #[arg(long)]
        no_tool_smoke: bool,

        /// Custom smoke prompt (default asks for AUTH_TEST_OK)
        #[arg(long)]
        prompt: Option<String>,

        /// Emit JSON report instead of human-readable output
        #[arg(long)]
        json: bool,

        /// Write the full auth-test report JSON to a file
        #[arg(long)]
        output: Option<String>,

        /// Show strict live provider/model E2E coverage instead of running auth tests
        #[arg(long, conflicts_with_all = ["login", "all_configured", "no_smoke", "no_tool_smoke", "prompt"])]
        coverage: bool,

        /// Fetch live model catalogs and verify context-window resolution for each model with metadata
        #[arg(long, conflicts_with_all = ["login", "no_smoke", "no_tool_smoke", "prompt", "coverage"])]
        context_audit: bool,

        /// Read coverage from this JSON file instead of the default live-test coverage ledger
        #[arg(long, requires = "coverage")]
        coverage_file: Option<String>,

        /// Maximum uncovered provider/model gaps to show in the text coverage report
        #[arg(long, requires = "coverage", default_value_t = 50)]
        coverage_limit: usize,
    },

    /// Save or restore the current set of open jcode windows across a system reboot
    Restart {
        #[command(subcommand)]
        action: RestartCommand,
    },

    /// Show a live macOS menu bar indicator with running/streaming session counts
    #[command(alias = "menu-bar", alias = "statusbar")]
    Menubar {
        /// Start the configured helper if missing, then exit (bundled Desktop).
        #[arg(long, hide = true, conflicts_with_all = ["once", "json"])]
        ensure: bool,

        /// Print the current counts once as text and exit (no menu bar item)
        #[arg(long)]
        once: bool,

        /// Emit the current counts as JSON and exit
        #[arg(long, conflicts_with = "once")]
        json: bool,
    },

    /// Serve the stable harness API on a Unix socket, for SDK clients.
    ///
    /// This is the endpoint the TypeScript SDK (`@1jehuang/jcode-sdk`) connects to. It
    /// ships in the released binary on purpose: the API is only "generally
    /// available" if reaching it does not require a Rust toolchain and a
    /// source checkout.
    #[cfg(unix)]
    #[command(name = "api-bridge", alias = "api")]
    ApiBridge {
        /// Path of the API socket to listen on (default: $XDG_RUNTIME_DIR/jcode-api.sock)
        ///
        /// Named `--api-socket` rather than `--socket` because the global
        /// `--socket` already selects the *internal daemon* socket, and clap
        /// binds the global first: a subcommand `--socket` silently pointed
        /// both ends of the bridge at the same path.
        #[arg(long = "api-socket")]
        api_socket: Option<String>,

        /// Serve one API connection on stdin/stdout (for SSH SDK clients).
        /// Starts the shared daemon if needed; does not create an API socket.
        #[arg(long, conflicts_with = "api_socket")]
        stdio: bool,

        /// On stdin EOF cancel and archive the current session if this bridge created it.
        #[arg(long, requires = "stdio")]
        cleanup_on_eof: bool,

        /// Require a serverless relay with native history and explicit Stop support.
        /// Older companions reject this flag before opening an unsafe relay.
        #[arg(long)]
        require_serverless_context: bool,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum AccountCommand {
    /// Open browser-based device authorization and wait for plan activation
    Login {
        /// Do not open a browser automatically; print the public approval URL instead
        #[arg(long, alias = "headless")]
        no_browser: bool,
    },
    /// Show canonical account, plan, and usage status from /v1/me
    Status {
        /// Emit JSON instead of human-readable output
        #[arg(long)]
        json: bool,
    },
    /// Open the public Jcode account management page
    Manage,
    /// Revoke the current key when reachable, then securely clear local state
    Logout,
}

#[derive(Subcommand, Debug)]
pub(crate) enum CloudCommand {
    /// Inspect or update the managed cloud runtime without interrupting work.
    Runtime {
        #[command(subcommand)]
        action: CloudRuntimeCommand,
    },
    /// Transfer explicit project environment requirements without exposing values.
    Env {
        #[command(subcommand)]
        action: CloudEnvCommand,
    },
    /// Manage disposable remote machines with mandatory automatic expiry.
    Ephemeral {
        #[command(subcommand)]
        action: CloudEphemeralCommand,
    },
    /// Upload, list, verify, and view cloud-synced sessions
    Sessions {
        #[command(subcommand)]
        action: CloudSessionsCommand,
    },

    /// Prepare the destination without reading or moving a live session.
    #[command(hide = true)]
    Prepare {
        #[command(flatten)]
        target: CloudMoveTarget,
        #[arg(long)]
        json: bool,
    },

    /// Internal: report the supported coordinated migration protocol.
    #[command(hide = true)]
    GroupProtocol,

    /// Replace the cloud checkout with this local Git repository, keeping a backup.
    /// Does not move a conversation or copy authentication or ignored files.
    Replace {
        #[command(flatten)]
        target: CloudMoveTarget,
        /// Confirm replacing the cloud checkout after preserving a backup.
        #[arg(long)]
        yes: bool,
        /// Validate the incoming snapshot and destination without replacing files.
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },

    /// Internal: receive a repository-only replacement archive.
    #[command(hide = true)]
    ReplaceReceive {
        #[arg(long)]
        dry_run: bool,
    },

    /// Move a live session (transcript, repo state, env notes) to a cloud host
    /// and keep working there. Your local files stay editable. Git reconciles
    /// both sides when the session comes back with `jcode cloud return`.
    /// Copies the session's Jcode-owned OpenAI/Claude OAuth login securely to
    /// the chosen host. Other accounts and external credentials stay local.
    Move {
        /// Session ID or name. Defaults to the session this command runs in.
        #[arg(long)]
        session: Option<String>,
        /// Include another independent session sharing this repository (repeatable).
        #[arg(long = "include-session", conflicts_with = "session_only")]
        include_sessions: Vec<String>,
        /// Move only this session instead of its associated swarm.
        #[arg(long)]
        session_only: bool,
        #[command(flatten)]
        target: CloudMoveTarget,
        /// Allow moving while the session is mid-turn (the agent itself runs /cloud).
        #[arg(long)]
        allow_active: bool,
        /// Prepare and verify only. Do not hand ownership to the cloud host.
        #[arg(long)]
        dry_run: bool,
        /// After a successful move, attach this terminal to the cloud session.
        #[arg(long)]
        attach: bool,
        #[arg(long)]
        json: bool,
    },

    /// Bring a moved session back: pull the cloud transcript and merge its git
    /// work into your local checkout with a normal 3-way merge.
    Return {
        #[arg(long)]
        session: Option<String>,
        #[command(flatten)]
        target: CloudMoveTarget,
        /// Bring the work back as refs only (refs/jcode-cloud/<session>/*) without touching the working tree.
        #[arg(long)]
        refs_only: bool,
        /// Keep local OAuth credentials instead of importing the cloud copy. Useful when recovering an old session after signing in again locally.
        #[arg(long)]
        keep_local_auth: bool,
        /// After returning, resume the session in this terminal.
        #[arg(long)]
        attach: bool,
        #[arg(long)]
        json: bool,
    },

    /// Show where moved sessions live and how their repos have diverged.
    Where {
        #[arg(long)]
        session: Option<String>,
        #[arg(long)]
        json: bool,
    },

    /// Fork a session into the cloud: copy its transcript into a new child
    /// session, move only the child, and optionally start it on a task. The
    /// original session keeps running here.
    Fork {
        /// Session to fork. Defaults to the session this command runs in.
        #[arg(long)]
        session: Option<String>,
        /// First task for the forked agent. It runs detached on the host.
        #[arg(long)]
        prompt: Option<String>,
        #[command(flatten)]
        target: CloudMoveTarget,
        #[arg(long)]
        json: bool,
    },

    /// Send a message to a cloud session. The turn runs detached on the
    /// host; check it with `jcode cloud status` or `jcode cloud wait`.
    Send {
        #[arg(long)]
        session: String,
        message: String,
        #[arg(long)]
        json: bool,
    },

    /// Show whether a cloud session is running, idle or failed, with its
    /// latest messages and run log. Read-only.
    Status {
        #[arg(long)]
        session: String,
        /// Number of recent transcript messages to include.
        #[arg(long, default_value_t = 6)]
        messages: usize,
        #[arg(long)]
        json: bool,
    },

    /// Block until a cloud session's detached turn finishes, then print status.
    Wait {
        #[arg(long)]
        session: String,
        /// Give up after this many seconds (exit code 2).
        #[arg(long, default_value_t = 1800)]
        timeout: u64,
        #[arg(long, default_value_t = 6)]
        messages: usize,
        #[arg(long)]
        json: bool,
    },

    /// Print the tail of a cloud session's detached run log.
    Logs {
        #[arg(long)]
        session: String,
        #[arg(long, default_value_t = 200)]
        lines: usize,
    },

    /// Show recent failed /cloud and /local attempts recorded on this machine.
    Problems {
        #[arg(long, default_value_t = 5)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },

    /// Read-only health check of the cloud path: account machine state, SSH
    /// reachability, remote jcode version, moved sessions and recent failures.
    Doctor {
        #[command(flatten)]
        target: CloudMoveTarget,
        #[arg(long)]
        json: bool,
    },

    /// Internal: remote side of `cloud status` (prints JSON).
    #[command(hide = true)]
    Inspect {
        #[arg(long)]
        session: String,
        #[arg(long, default_value_t = 6)]
        messages: usize,
        #[arg(long, default_value_t = 40)]
        log_lines: usize,
    },

    /// Internal: remote side of `cloud send` (starts a detached turn).
    #[command(hide = true)]
    RunDetached {
        #[arg(long)]
        session: String,
        message: String,
    },

    /// Attach this terminal to a session that lives on a cloud host.
    Attach {
        #[arg(long)]
        session: Option<String>,
    },

    /// Show, wake, or stop the Jcode Cloud machine included with your Jcode
    /// subscription. Its disk persists while it sleeps.
    Machine {
        #[arg(value_enum, default_value = "status")]
        action: CloudMachineAction,
    },

    /// Internal: SSH ProxyCommand that wakes and authorizes the managed machine.
    #[command(hide = true)]
    Proxy,

    /// Internal: transfer one named OAuth account over the private SSH channel.
    #[command(hide = true)]
    Credentials {
        #[arg(long = "provider", id = "cloud_credential_provider")]
        provider: String,
        #[arg(long = "account", id = "cloud_credential_account")]
        account: String,
        /// Export to stdout instead of importing from stdin.
        #[arg(long)]
        export: bool,
    },

    /// Internal: import the account router's API keys, provider token stores
    /// and auto-switch pool from stdin over the private SSH channel.
    #[command(hide = true)]
    RouterCredentials,

    /// Internal: remote side of `cloud move` (reads a bundle tarball on stdin).
    #[command(hide = true)]
    Receive {
        #[arg(long)]
        json: bool,
    },

    /// Internal: remote side of `cloud move` commit phase.
    #[command(hide = true)]
    Activate {
        #[arg(long)]
        session: String,
        #[arg(long)]
        epoch: u64,
    },

    /// Internal: remote side of `cloud return` (writes a bundle tarball to stdout).
    #[command(hide = true)]
    Export {
        #[arg(long)]
        session: String,
        #[arg(long)]
        epoch: u64,
        /// Opt in only when the returning client can acknowledge completion.
        #[arg(long)]
        require_completion: bool,
    },

    /// Internal: acknowledge a durable local return and permanently fence the cloud owner.
    #[command(hide = true)]
    CompleteReturn {
        #[arg(long)]
        session: String,
        #[arg(long)]
        epoch: u64,
    },

    /// Internal: restore cloud ownership after a rejected credential return.
    #[command(hide = true)]
    CancelReturn {
        #[arg(long)]
        session: String,
        #[arg(long)]
        epoch: u64,
    },
}

#[derive(clap::ValueEnum, Debug, Clone, Copy)]
pub(crate) enum CloudMachineAction {
    Status,
    Wake,
    Stop,
    /// Internal: prepare local managed SSH credentials without contacting cloud.
    #[value(hide = true)]
    PrepareSsh,
}

#[derive(Parser, Debug, Clone, Default)]
pub(crate) struct CloudMoveTarget {
    /// SSH host alias for the cloud machine. Defaults to $JCODE_CLOUD_HOST,
    /// else your subscription's managed Jcode Cloud machine (`jcode-cloud`).
    #[arg(long)]
    pub(crate) host: Option<String>,
    /// Remote jcode binary (name or path). Defaults to `jcode`.
    #[arg(long)]
    pub(crate) remote_binary: Option<String>,
    /// Local command used in place of `ssh <host>` (for tests and custom
    /// transports). Receives the remote shell command as its final argument.
    /// Also read from $JCODE_CLOUD_TRANSPORT.
    #[arg(long, hide = true)]
    pub(crate) transport: Option<String>,
}

mod cloud_sessions;
pub(crate) use cloud_sessions::*;

#[path = "args/restart.rs"]
mod restart;
pub(crate) use restart::RestartCommand;
#[derive(Subcommand, Debug)]
pub(crate) enum ModelCommand {
    /// List model names you can pass to -m/--model
    List {
        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,

        /// List reasoning effort levels for the selected provider and model instead
        #[arg(long)]
        efforts: bool,

        /// Show provider/selection summary before the list
        #[arg(long)]
        verbose: bool,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum SessionCommand {
    /// Rename a saved session's human-readable name/title
    Rename {
        /// Session ID or memorable short name, e.g. fox
        session: String,

        /// New session name/title
        #[arg(required_unless_present = "clear")]
        name: Option<String>,

        /// Clear the custom session name/title
        #[arg(long, conflicts_with = "name")]
        clear: bool,

        /// Emit JSON instead of human-readable output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum ProviderCommand {
    /// List provider IDs you can pass to -p/--provider
    List {
        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Show the currently requested and resolved provider selection
    Current {
        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Add a named OpenAI-compatible API provider profile
    Add {
        /// Profile name used with --provider-profile and config defaults, e.g. my-gateway
        name: String,

        /// OpenAI-compatible API base URL, e.g. https://llm.example.com/v1
        #[arg(long, alias = "api-base")]
        base_url: String,

        /// Default model id for this provider profile
        #[arg(short, long)]
        model: String,

        /// Optional model context window in tokens
        #[arg(long)]
        context_window: Option<usize>,

        /// Environment variable name that contains the API key
        #[arg(long, conflicts_with = "no_api_key")]
        api_key_env: Option<String>,

        /// API key value to store in jcode's private provider env file. Prefer --api-key-stdin for shell history safety.
        #[arg(long, conflicts_with_all = ["api_key_stdin", "no_api_key"])]
        api_key: Option<String>,

        /// Read the API key from stdin and store it in jcode's private provider env file
        #[arg(long, conflicts_with = "no_api_key")]
        api_key_stdin: bool,

        /// Configure the provider with no API key/authentication
        #[arg(long, conflicts_with_all = ["api_key", "api_key_stdin", "api_key_env"])]
        no_api_key: bool,

        /// Authentication style for the API key
        #[arg(long, value_enum)]
        auth: Option<ProviderAuthArg>,

        /// Header name when --auth api-key is used (default: api-key)
        #[arg(long)]
        auth_header: Option<String>,

        /// Private env file name under jcode's app config directory for stored API keys
        #[arg(long)]
        env_file: Option<String>,

        /// Make this profile the startup default provider/model
        #[arg(long, alias = "default")]
        set_default: bool,

        /// Replace an existing profile with the same name
        #[arg(long)]
        overwrite: bool,

        /// Allow provider-routing features for OpenRouter-style gateways
        #[arg(long)]
        provider_routing: bool,

        /// Fetch/list models from the provider's /models endpoint
        #[arg(long)]
        model_catalog: bool,

        /// Emit JSON instead of human-readable setup output
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum AuthCommand {
    /// Import one selected OAuth login from a trusted client (never overwrites a store)
    Import {
        /// Read the private credential envelope from stdin, never from command arguments
        #[arg(long, required = true)]
        stdin: bool,

        /// Emit a secret-free JSON acknowledgement
        #[arg(long)]
        json: bool,
    },
    /// Show configured authentication status for model/tool providers
    Status {
        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },
    /// Diagnose provider auth issues and suggest next steps
    Doctor {
        /// Optional provider id or alias to focus diagnosis on one provider
        #[arg(id = "auth_provider", value_name = "PROVIDER")]
        provider: Option<String>,

        /// Run live post-login validation for configured providers during diagnosis
        #[arg(long)]
        validate: bool,

        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum AmbientCommand {
    /// Show ambient mode status
    Status,
    /// Show recent ambient activity log
    Log,
    /// Manually trigger an ambient cycle
    Trigger,
    /// Stop ambient mode
    Stop,
    /// Run an ambient cycle in a visible TUI (internal, spawned by the ambient runner)
    #[command(hide = true)]
    RunVisible,
}

#[derive(Subcommand, Debug)]
pub(crate) enum MemoryCommand {
    /// List all stored memories
    List {
        /// Filter by scope (project, global, all)
        #[arg(short, long, default_value = "all")]
        scope: String,

        /// Filter by tag
        #[arg(short, long)]
        tag: Option<String>,
    },

    /// Search memories by query
    Search {
        /// Search query
        query: String,

        /// Use Jev relevance decisions instead of local keyword search (requires Jev access)
        #[arg(short, long)]
        semantic: bool,
    },

    /// Export memories to a JSON file
    Export {
        /// Output file path
        output: String,

        /// Export scope (project, global, all)
        #[arg(short, long, default_value = "all")]
        scope: String,
    },

    /// Import memories from a JSON file
    Import {
        /// Input file path
        input: String,

        /// Import scope (project, global)
        #[arg(short, long, default_value = "project")]
        scope: String,

        /// Overwrite existing memories with same ID
        #[arg(long)]
        overwrite: bool,
    },

    /// Forget a memory by ID (searches project then global scope)
    Forget {
        /// Memory ID to forget
        id: String,
    },

    /// Distill accumulated memory evidence into draft skills for review
    ///
    /// Runs the same pass the session finalize runs, without the once-a-day
    /// rate limit, and writes drafts to `<jcode_dir>/skills/.proposals/`.
    Distill {
        /// Report what would be proposed without writing drafts
        #[arg(long)]
        dry_run: bool,
    },

    /// Accept a skill proposal draft: install it into skills/ and link its
    /// evidence memories (`derived_from` edges + an invocation row)
    SkillAccept {
        /// Path to the draft in `<jcode_dir>/skills/.proposals/` (or any .md draft)
        draft: String,
    },

    /// Show memory statistics
    Stats,

    /// Fill missing provenance locators from session sources and reinforcements
    ///
    /// Dry run unless --apply. Never invents a locator: rows with no source and
    /// no reinforcement stay untouched.
    LocatorBackfill {
        /// Write the derived locators
        #[arg(long)]
        apply: bool,

        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Merge exact duplicate memories inside each store
    ///
    /// Duplicates are archived (never deleted) after their tags, subject key,
    /// metrics and graph edges move to the canonical row. Two memories that
    /// merely share a subject key are not considered duplicates.
    Dedupe {
        /// Archive the duplicates instead of only reporting them
        #[arg(long)]
        apply: bool,

        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Re-extract memories from historical session transcripts
    ///
    /// Dry run unless --apply. Select sessions with repeated --session flags or
    /// a soft-delete/recovery manifest whose rows carry a session source.
    ReExtract {
        /// Session id to replay (repeatable)
        #[arg(long = "session")]
        sessions: Vec<String>,

        /// Manifest JSON containing rows with `source` session ids
        #[arg(long)]
        manifest: Option<String>,

        /// Only include manifest rows carrying this tier name
        #[arg(long)]
        tier: Option<String>,

        /// Maximum number of sessions to process
        #[arg(long, default_value_t = 10)]
        limit: usize,

        /// Approximate transcript characters per extraction chunk (0 disables chunking)
        #[arg(long, default_value_t = 12_000)]
        chunk_chars: usize,

        /// Maximum chunks to process per session
        #[arg(long, default_value_t = 20)]
        max_chunks: usize,

        /// Write extracted memories through the governed admission pipeline
        #[arg(long)]
        apply: bool,

        /// Ignore the automatic extraction source-health pause
        #[arg(long)]
        force: bool,

        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Inspect and resolve the memory review queue
    Review {
        /// list, triage, accept, accept-batch, prune-stale, reject, defer, reopen, or retarget
        #[arg(default_value = "list")]
        action: String,

        /// Review item id (required for accept/reject/defer/reopen/retarget)
        id: Option<String>,

        /// Filter for list: pending, accepted, rejected, deferred, all
        #[arg(long, default_value = "pending")]
        status: String,

        /// Reviewer name recorded on accept/reject/defer
        #[arg(long, default_value = "user")]
        reviewer: String,

        /// Optional note
        #[arg(long)]
        note: Option<String>,

        /// Comma-separated actions for accept-batch (empty means all)
        #[arg(long)]
        actions: Option<String>,

        /// Corrected admission action for retarget: insert or relate
        #[arg(long)]
        new_action: Option<String>,

        /// Maximum items for accept-batch
        #[arg(long, default_value_t = 100)]
        max: usize,

        /// Minimum extraction confidence for accept-batch, e.g. 0.8
        #[arg(long)]
        min_confidence: Option<f32>,

        /// Minimum similarity for targeted accept-batch actions, e.g. 0.4
        #[arg(long)]
        min_similarity: Option<f32>,

        /// Exact project directory filter for accept-batch/prune-stale
        #[arg(long)]
        project: Option<String>,

        /// Write accepted items instead of only reporting them
        #[arg(long)]
        apply: bool,

        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Show memory health: distribution, conflicts, review backlog and provenance gaps
    Health {
        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Inspect or resume automatic extraction source health
    Source {
        /// status or resume
        #[arg(default_value = "status")]
        action: String,

        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Discover conservative relates_to edges from subject keys and shared tags
    Links {
        /// discover or apply
        #[arg(default_value = "discover")]
        action: String,

        /// Proposal JSON file (required for apply)
        #[arg(long)]
        path: Option<String>,

        /// Write the discovered/applied edges instead of only reporting them
        #[arg(long)]
        apply: bool,

        /// Maximum suggestions to print (the report always includes totals)
        #[arg(long, default_value_t = 50)]
        limit: usize,

        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Audit legacy JSON snapshots against the active SQLite backend
    Storage {
        /// audit, legacy-merge, quarantine-legacy, engineering-audit, engineering-prune, or engineering-compact
        #[arg(default_value = "audit")]
        action: String,

        /// Rename stale legacy JSON files aside (quarantine-legacy only)
        #[arg(long)]
        apply: bool,

        /// Backfill missing edges for common memories (legacy-merge only)
        #[arg(long)]
        repair_edges: bool,

        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Clear test memory storage (used by debug sessions)
    ClearTest,

    /// Reclassify residual (v1 `fact`) memories into the v2 type split
    ///
    /// Rules, contracts and perishable environment facts become `process_rule`,
    /// `contract` and `env_fact` respectively (see `classify_residual_type`).
    /// Everything else stays in the residual `observation` bucket. Dry run
    /// unless `--apply` is passed.
    Reclassify {
        /// Write the changes instead of reporting them
        #[arg(long)]
        apply: bool,

        /// Also stamp a derived retrieval anchor (`subject_key`) on instances
        /// that have none, which is every row written before v2
        #[arg(long)]
        subject_keys: bool,
    },

    /// Normalize every stored memory graph onto the current ontology.
    ///
    /// Retypes residual `fact` rows, canonicalizes the legacy `fact` bucket to
    /// `observation`, cleans tags, fills missing `subject_key` anchors, repairs
    /// lifecycle flags, demotes identityless entities, drops deprecated
    /// `in_cluster` edges and removes dangling edges. Dry run unless `--apply`
    /// is passed. Run while other jcode sessions are idle: the apply pass
    /// rewrites each store snapshot.
    Migrate {
        /// Write the changes instead of reporting them
        #[arg(long)]
        apply: bool,
    },

    /// Inspect, validate, apply or roll back the ontology stored with memory
    Ontology {
        #[command(subcommand)]
        action: OntologyCommand,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum SkillCommand {
    /// List installed skills with version and status
    List,

    /// Show one installed skill
    Show {
        name: String,
        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Validate an installed skill name or a SKILL.md path
    Validate {
        target: String,
        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },

    /// Update an installed skill from a draft
    Update {
        draft: String,
        /// Confirm an L3 contract change
        #[arg(long)]
        confirm: bool,
    },

    /// Restore a snapshotted skill version
    Rollback { name: String, version: String },

    /// List snapshotted versions for a skill
    History { name: String },

    /// Show skill and proposal health
    Health {
        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum CodeCommand {
    /// Validate a code-ontology design map against an ontology and source tree
    Validate {
        /// Path to the YAML/JSON design map
        file: String,

        /// Repository root used to resolve source paths (defaults to cwd)
        #[arg(long)]
        root: Option<String>,

        /// Ontology JSON file (defaults to the compiled default ontology)
        #[arg(long)]
        ontology: Option<String>,

        /// Emit JSON instead of plain text
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Debug)]
pub(crate) enum OntologyCommand {
    /// Show the ontology stored with the project/global memory store
    Show {
        #[arg(long, default_value = "project")]
        scope: String,

        #[arg(long)]
        json: bool,
    },

    /// Validate an ontology patch file against the current store
    Validate {
        file: String,
        #[arg(long)]
        json: bool,
    },

    /// Apply an ontology patch. Dry-run unless `--apply` is passed.
    Apply {
        file: String,

        #[arg(long, default_value = "project")]
        scope: String,

        /// Write the patch instead of reporting what it would change
        #[arg(long)]
        apply: bool,

        #[arg(long)]
        json: bool,
    },

    /// Show installed ontology snapshots (newest last)
    History {
        #[arg(long, default_value = "project")]
        scope: String,

        #[arg(long)]
        json: bool,
    },

    /// Restore an ontology version from the store's history
    Rollback {
        version: u32,

        #[arg(long, default_value = "project")]
        scope: String,
    },
}

#[cfg(test)]
mod tests;
