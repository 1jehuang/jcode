//! CLI flags
#[derive(Debug, Clone)]
pub struct CliFlags {
    pub verbose: bool,
    pub quiet: bool,
    pub help: bool,
    pub print_mode: bool,
    pub continue_session: bool,
    pub resume_session: Option<String>,
}
impl CliFlags {
    pub fn parse() -> Self { Self::default() }
}
impl Default for CliFlags {
    fn default() -> Self {
        Self { verbose: false, quiet: false, help: false,
            print_mode: false, continue_session: false, resume_session: None }
    }
}
pub fn parse_cli_flags(_args: &[String]) -> CliFlags { CliFlags::default() }
