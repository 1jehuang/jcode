//! CLI flag definitions and parsing
//! 
//! This module has been moved to `crates/carpai-cli/src/cli/cli_flags.rs`.
//! For now, this is a stub module.

pub struct CliFlags {
    pub verbose: bool,
    pub quiet: bool,
    pub help: bool,
}

impl CliFlags {
    pub fn parse() -> Self {
        Self {
            verbose: false,
            quiet: false,
            help: false,
        }
    }
}