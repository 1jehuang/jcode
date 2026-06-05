//! CLI arguments stub
pub struct Args {
    pub provider: String,
    pub cwd: Option<String>,
    pub verbose: bool,
    pub command: Option<String>,
    pub resume: Option<String>,
}
impl Args {
    pub fn parse() -> Self { Self { provider: "auto".into(), cwd: None, verbose: false, command: None, resume: None } }
}
pub type Command = String;
pub type AmbientCommand = String;
pub type ProviderAuthArg = String;
pub type DebugCommand = String;
pub type McpCommand = String;

