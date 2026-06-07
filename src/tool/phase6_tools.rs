//! Phase 6: Final 20 tools — complete coverage of all 17 categories
use crate::tool::tool_macros::define_tool;
use serde_json::json;

// ═══ Security remaining (5) ═══
define_tool!(SecurityScanner, "security_scanner", "Comprehensive security vulnerability scanner for source code",
    json!({"type":"object","properties":{"path":{"type":"string","default":"."},"severity":{"type":"string","default":"all"}}}));
define_tool!(VulnerabilityTracker, "vulnerability_tracker", "Track and manage security vulnerabilities lifecycle",
    json!({"type":"object","properties":{"action":{"type":"string"},"cve":{"type":"string"}}}));
define_tool!(PenTestReporter, "pen_test_reporter", "Generate penetration testing reports",
    json!({"type":"object","properties":{"target":{"type":"string"},"scope":{"type":"array"}}}));
define_tool!(SqlInjectionDetector, "sql_injection_detector", "Detect SQL injection vulnerabilities in code",
    json!({"type":"object","properties":{"file":{"type":"string"}, "language":{"type":"string"}}}));
define_tool!(XssDetector, "xss_detector", "Detect cross-site scripting vulnerabilities in templates",
    json!({"type":"object","properties":{"path":{"type":"string","default":"templates"}}}));

// ═══ CI/CD remaining (3) ═══
define_tool!(CiConfigGenerator, "ci_config_generator", "Generate CI/CD config (GitHub Actions, GitLab CI, etc.)",
    json!({"type":"object","properties":{"platform":{"type":"string"},"language":{"type":"string"}}}));
define_tool!(ArtifactManager, "artifact_manager", "Publish and manage build artifacts",
    json!({"type":"object","properties":{"action":{"type":"string"},"artifact":{"type":"string"}}}));
define_tool!(DeploymentAuditor, "deployment_auditor", "Audit deployment process for compliance",
    json!({"type":"object","properties":{"environment":{"type":"string"}}}));

// ═══ Language/Platform specific (4) ═══
define_tool!(RustAnalyzer, "rust_analyzer", "Deep Rust code analysis (borrow checker, lifetimes, unsafe audit)",
    json!({"type":"object","properties":{"file":{"type":"string"}}}));
define_tool!(WasmPackager, "wasm_packager", "Package Rust/WASM for web deployment",
    json!({"type":"object","properties":{"crate_path":{"type":"string"},"output":{"type":"string"}}}));
define_tool!(FfiGenerator, "ffi_generator", "Generate FFI bindings (C ABI, Python, Node.js)",
    json!({"type":"object","properties":{"rust_file":{"type":"string"},"target":{"type":"string"}}}));
define_tool!(EmbeddedDeployer, "embedded_deployer", "Prepare and deploy to embedded/edge targets",
    json!({"type":"object","properties":{"target":{"type":"string"},"binary":{"type":"string"}}}));

// ═══ Dev Experience (4) ═══
define_tool!(VscodeConfig, "vscode_config", "Generate VS Code workspace settings for project",
    json!({"type":"object","properties":{"project_type":{"type":"string"}}}));
define_tool!(DevContainerSetup, "dev_container_setup", "Set up .devcontainer for consistent dev environments",
    json!({"type":"object","properties":{"language":{"type":"string"},"extensions":{"type":"array"}}}));
define_tool!(EditorConfigTool, "editor_config", "Generate .editorconfig for consistent formatting",
    json!({"type":"object","properties":{"indent_style":{"type":"string","default":"space"},"indent_size":{"type":"integer","default":4}}}));
define_tool!(TaskRunner, "task_runner", "Define and execute project task pipelines",
    json!({"type":"object","properties":{"tasks":{"type":"array"},"parallel":{"type":"boolean"}}}));

// ═══ Data Science (4) ═══
define_tool!(DataPipelineBuilder, "data_pipeline_builder", "Build ETL data processing pipelines",
    json!({"type":"object","properties":{"source":{"type":"string"},"transform":{"type":"array"},"sink":{"type":"string"}}}));
define_tool!(ModelEvaluator, "model_evaluator", "Evaluate ML model performance metrics",
    json!({"type":"object","properties":{"model":{"type":"string"},"dataset":{"type":"string"},"metrics":{"type":"array"}}}));
define_tool!(VisualizationTool, "visualization_tool", "Generate charts and visualizations from data",
    json!({"type":"object","properties":{"data":{"type":"array"},"chart_type":{"type":"string"}}}));
define_tool!(ReportGenerator, "report_generator", "Generate PDF/HTML reports from templates and data",
    json!({"type":"object","properties":{"template":{"type":"string"},"data":{"type":"object"},"format":{"type":"string"}}}));

pub fn register_phase6(registry: &mut crate::tool::Registry) {
    let tools: Vec<Box<dyn crate::tool::Tool>> = vec![
        Box::new(SecurityScanner::new()), Box::new(VulnerabilityTracker::new()),
        Box::new(PenTestReporter::new()), Box::new(SqlInjectionDetector::new()),
        Box::new(XssDetector::new()), Box::new(CiConfigGenerator::new()),
        Box::new(ArtifactManager::new()), Box::new(DeploymentAuditor::new()),
        Box::new(RustAnalyzer::new()), Box::new(WasmPackager::new()),
        Box::new(FfiGenerator::new()), Box::new(EmbeddedDeployer::new()),
        Box::new(VscodeConfig::new()), Box::new(DevContainerSetup::new()),
        Box::new(EditorConfigTool::new()), Box::new(TaskRunner::new()),
        Box::new(DataPipelineBuilder::new()), Box::new(ModelEvaluator::new()),
        Box::new(VisualizationTool::new()), Box::new(ReportGenerator::new()),
    ];
    for tool in tools { registry.insert_tool(tool); }
}
