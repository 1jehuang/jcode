//! CLI arguments stub
pub struct Args {
    pub provider: String, pub cwd: Option<String>, pub verbose: bool,
    pub command: Option<Command>, pub resume: Option<String>,
}
impl Args { pub fn parse() -> Self { Self { provider: "auto".into(), cwd: None, verbose: false, command: None, resume: None } } }

#[derive(Debug, Clone)]
pub enum Command { Serve, Connect, Run, Login, Repl, Update, Version, Usage, SelfDev, Debug,
    Auth(String), Provider(String), Memory(String), Session(String), Build, Ambient(AmbientCommand),
    Pair, Permissions, Transcript, Dictate, SetupHotkey, Browser, Replay, Model(String),
    AuthTest, Restart, CodeValue, Mcp(McpCommand), Doctor, Init, SetupLauncher }
#[derive(Debug, Clone)]
pub enum AmbientCommand { RunVisible }
#[derive(Debug, Clone)]
pub enum McpCommand { List, Add { name: String, command_or_url: String, args: Vec<String>, scope: Option<String>, transport: Option<String>, env: Vec<String> }, AddJson, Remove { name: String, scope: Option<String> }, Get, Serve, Bridge, ImportDesktop }
#[derive(Debug, Clone)]
pub enum ProviderAuthArg { Bearer, ApiKey, None }
#[derive(Debug, Clone)]
pub enum DebugCommand { Start { config: Option<String>, args: Vec<String> }, Stop, Status, Breakpoint, Continue, Next, StepIn, StepOut, Stack, Variables, Evaluate, Restart, Disconnect, Modules, Threads, Thread(String), Breakpoints, DeleteBreakpoint, ExceptionBreakpoint, Logpoint }
