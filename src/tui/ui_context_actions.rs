//! Context action types (stub - full impl in crates/carpai-cli)

use std::path::PathBuf;

pub struct ContextActionGenerator;
pub struct ContextActionConfig;

pub struct AnalyzedContext {
    pub file_paths: Vec<PathWithContext>,
    pub urls: Vec<UrlWithContext>,
    pub git_refs: Vec<GitRefWithContext>,
    pub errors: Vec<ErrorWithContext>,
    pub code_symbols: Vec<CodeSymbolRef>,
    pub package_refs: Vec<PackageRef>,
    pub docker_images: Vec<DockerImageRef>,
    pub commands: Vec<RecognizedCommand>,
}

#[derive(Debug, Clone)]
pub struct PathWithContext { pub path: PathBuf }
#[derive(Debug, Clone)]
pub struct UrlWithContext { pub url: String }
#[derive(Debug, Clone)]
pub struct GitRefWithContext { pub ref_path: String }
#[derive(Debug, Clone)]
pub struct ErrorWithContext { pub message: String }
#[derive(Debug, Clone)]
pub struct CodeSymbolRef { pub name: String }
#[derive(Debug, Clone)]
pub struct PackageRef { pub name: String }
#[derive(Debug, Clone)]
pub struct DockerImageRef { pub name: String }
#[derive(Debug, Clone)]
pub struct RecognizedCommand { pub command: String }
