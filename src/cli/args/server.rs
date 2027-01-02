use clap::Subcommand;

#[derive(Subcommand, Debug)]
pub(crate) enum ServerCommand {
    /// Internal native client protocol bridge over stdin/stdout (for SSH attach)
    #[cfg(unix)]
    #[command(hide = true)]
    Stdio,

    /// Serve workspace tool calls for a remote runtime (`JCODE_EXEC_WORKER` over stdio,
    /// or outbound reverse connection via `--connect`). Holds no model credentials.
    ExecWorker {
        /// Connect outbound to a remote serverless gateway (e.g. `https://runtime.jcode.sh`)
        #[arg(long)]
        connect: Option<String>,
        /// Session ID to attach to when using `--connect`
        #[arg(long)]
        session: Option<String>,
        /// Signed `X-Jcode-Tenant-Grant` token when using `--connect`
        #[arg(long)]
        grant: Option<String>,
        /// Local workspace directory to expose to the remote runtime
        #[arg(long)]
        workdir: Option<std::path::PathBuf>,
        /// Execution environment name shown to the agent's `env` tool
        /// (default: JCODE_EXEC_ENV_NAME or the hostname), e.g. `jcode-cloud`
        #[arg(long)]
        env_name: Option<String>,
        /// Reconnect after disconnects instead of exiting
        #[arg(long)]
        persist: bool,
    },

    /// Share this computer with your Jcode Cloud chats until Ctrl-C.
    ///
    /// Sign in first with `jcode account login`. This connects directly to
    /// https://runtime.jcode.sh. Selected chats get full local shell access
    /// as your user. The working directory is not a sandbox.
    #[command(group(clap::ArgGroup::new("scope").required(true).args(["session", "all_chats"])))]
    Share {
        /// Allow only this Cloud chat (session_exec-...)
        #[arg(long, value_name = "ID", value_parser = parse_share_session)]
        session: Option<String>,
        /// Allow all current and future Cloud chats on your signed-in account
        #[arg(long)]
        all_chats: bool,
        /// Device name for the env tool (default: this computer's hostname)
        #[arg(long, value_parser = parse_share_name)]
        name: Option<String>,
        /// Local starting directory (default: current directory)
        #[arg(long)]
        workdir: Option<std::path::PathBuf>,
    },

    /// Manage persistent access to this Linux computer for your signed-in Jcode account.
    #[cfg(target_os = "linux")]
    Laptop {
        #[command(subcommand)]
        action: LaptopCommand,
    },

    /// Run the multi-tenant serverless agent gateway (`start_agent_gateway`)
    /// wired to the real Agent loop and reverse-connected exec-workers.
    ServerlessGateway {
        /// Listen address (default: JCODE_GATEWAY_BIND or 0.0.0.0:8788)
        #[arg(long)]
        bind: Option<String>,
        /// Per-tenant isolated storage root (default: JCODE_GATEWAY_STORAGE_ROOT or /var/lib/jcode-serverless)
        #[arg(long)]
        storage_root: Option<std::path::PathBuf>,
        /// Out-of-process Auth Proxy URL (default: JCODE_AUTH_PROXY_URL or http://127.0.0.1:8787)
        #[arg(long)]
        auth_proxy: Option<String>,
    },

    /// Start the background server if it is not already running.
    Start {
        /// Emit JSON instead of human-readable text
        #[arg(long)]
        json: bool,
    },

    /// Internal: hold a lightweight connection open until stdin closes.
    #[command(hide = true)]
    Keepalive,

    /// Pin the shared server channel to an installed version.
    ///
    /// Defaults to the active `current` version. This only selects the daemon's
    /// binary; run `jcode server reload` separately to apply it.
    Promote {
        /// Installed version to promote (defaults to the current channel)
        version: Option<String>,

        /// Emit JSON instead of human-readable text
        #[arg(long)]
        json: bool,
    },

    /// Gracefully reload the running background server onto the newest binary.
    ///
    /// This is the preferred way to pick up an upgrade: the daemon hands its
    /// live sessions off to a freshly exec'd server (the same path `/reload`
    /// uses), so headless/swarm work is preserved instead of being killed. It
    /// does not wait for idle: running turns are interrupted and resumed, and
    /// Bash commands keep running. A hosted relay is the exception. It reloads
    /// once idle, because nothing else can reattach to its running turns. If
    /// no server is running, this is a no-op. Use `server stop --force` only
    /// when you need to hard-retire a wedged daemon.
    Reload {
        /// Reload even if the running server is already on the newest binary.
        #[arg(long)]
        force: bool,

        /// Emit JSON instead of human-readable text
        #[arg(long)]
        json: bool,
    },

    /// Stop the running background server and clear its socket.
    ///
    /// Prefer `server reload` after an upgrade; it preserves live sessions.
    /// `stop` terminates the daemon (SIGTERM, escalating to SIGKILL), which
    /// drops any in-flight headless/swarm sessions, so it requires `--force`
    /// as a deliberate acknowledgement.
    Stop {
        /// Confirm that terminating the daemon (and dropping live sessions) is intended.
        #[arg(long)]
        force: bool,

        /// Emit JSON instead of human-readable text
        #[arg(long)]
        json: bool,
    },
}

#[cfg(target_os = "linux")]
#[derive(Subcommand, Debug)]
pub(crate) enum LaptopCommand {
    /// Give all your current and future Cloud sessions full local shell access.
    ///
    /// Requires a saved `jcode account login`. Starts with your systemd user
    /// manager until `jcode server laptop disable`. Not a sandbox.
    Enable {
        /// Device name for the env tool
        #[arg(long, default_value = "laptop", value_parser = parse_share_name)]
        name: String,
        /// Local starting directory (default: your home directory)
        #[arg(long)]
        workdir: Option<std::path::PathBuf>,
    },
    /// Revoke local access and remove the service, even when signed out
    Disable,
    /// Show local enrollment and service status without contacting Cloud
    Status,
    /// Internal entrypoint for the enrolled systemd user service
    #[command(hide = true)]
    Run,
}

fn parse_share_session(value: &str) -> Result<String, &'static str> {
    crate::serverless::gateway::valid_mobile_id(value)
        .then(|| value.to_owned())
        .ok_or("expected a Cloud chat ID starting with session_exec-")
}

fn parse_share_name(value: &str) -> Result<String, &'static str> {
    crate::serverless::gateway::valid_device_name(value)
        .then(|| value.to_owned())
        .ok_or("choose a non-reserved name like xps14 (1-48 ASCII letters or digits, with ._- allowed after the first character)")
}
