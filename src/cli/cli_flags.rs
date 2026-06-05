//! CLI flags stub
#[derive(Debug, Clone)]
pub struct CliFlags {
    pub verbose: bool, pub quiet: bool, pub help: bool,
    pub print_mode: Option<String>, pub continue_session: Option<String>,
    pub resume_session: Option<String>,
}
impl CliFlags {
    pub fn parse() -> Self { Self { verbose: false, quiet: false, help: false,
        print_mode: None, continue_session: None, resume_session: None } }
}
impl Default for CliFlags { fn default() -> Self { Self::parse() } }
pub fn parse_cli_flags() -> CliFlags { CliFlags::parse() }
