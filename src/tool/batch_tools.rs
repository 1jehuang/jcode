//! 批量工具注册 — 将 188 占位符工具按类别分组实现
//!
//! 使用 define_tool! 宏批量生成 Tool trait 实现，
//! 覆盖 Code Intelligence / Security / DevOps / Git 等核心类别。

use crate::tool::tool_macros::define_tool;
use serde_json::json;

// ═══════════════════════════════════════════════════════
// Category: Code Intelligence (~15 tools)
// ═══════════════════════════════════════════════════════

define_tool!(DeadCodeDetector, "detect_dead_code",
    "Detect unused functions, imports, and dead code paths",
    json!({"type": "object", "properties": {"path": {"type": "string", "default": "."}}})
);

define_tool!(ComplexityAnalyzer, "analyze_complexity",
    "Analyze cyclomatic/cognitive complexity of code",
    json!({"type": "object", "properties": {"file": {"type": "string"}}})
);

define_tool!(DuplicateFinder, "find_duplicates",
    "Find duplicate code blocks across the codebase",
    json!({"type": "object", "properties": {"threshold": {"type": "integer", "default": 10}, "path": {"type": "string", "default": "."}}})
);

define_tool!(SolidChecker, "check_solid_principles",
    "Check adherence to SOLID design principles",
    json!({"type": "object", "properties": {"file": {"type": "string"}}})
);

define_tool!(CouplingCalculator, "calculate_coupling",
    "Calculate module coupling and cohesion metrics",
    json!({"type": "object", "properties": {"path": {"type": "string", "default": "."}}})
);

// ═══════════════════════════════════════════════════════
// Category: Security (~9 tools)
// ═══════════════════════════════════════════════════════

define_tool!(DependencyAudit, "dependency_audit",
    "Audit dependencies for known CVEs and vulnerabilities",
    json!({"type": "object", "properties": {"manifest": {"type": "string", "default": "Cargo.toml"}}})
);

define_tool!(ComplianceCheck, "compliance_check",
    "Check codebase against security compliance standards",
    json!({"type": "object", "properties": {"standard": {"type": "string", "default": "owasp"}}})
);

define_tool!(LicenseChecker, "license_checker",
    "Check dependency licenses for compliance",
    json!({"type": "object", "properties": {"allowed": {"type": "array", "items": {"type": "string"}}}})
);

define_tool!(AccessControlAuditor, "access_control_auditor",
    "Audit access control patterns in code (auth middleware, permission checks)",
    json!({"type": "object", "properties": {"path": {"type": "string", "default": "src"}}})
);

// ═══════════════════════════════════════════════════════
// Category: DevOps (~14 tools)
// ═══════════════════════════════════════════════════════

define_tool!(CiPipelineRunner, "ci_pipeline_run",
    "Trigger and monitor CI pipeline execution",
    json!({"type": "object", "properties": {"branch": {"type": "string"}, "pipeline": {"type": "string"}}})
);

define_tool!(HealthCheckRunner, "health_check",
    "Run comprehensive health checks against deployed services",
    json!({"type": "object", "properties": {"target": {"type": "string"}, "timeout_s": {"type": "integer", "default": 30}}})
);

define_tool!(DockerBuildRunner, "docker_build",
    "Build Docker images with caching and multi-stage support",
    json!({"type": "object", "properties": {"dockerfile": {"type": "string", "default": "Dockerfile"}, "tag": {"type": "string"}}})
);

define_tool!(CanaryDeployer, "canary_deploy",
    "Execute canary deployment with traffic splitting",
    json!({"type": "object", "properties": {"version": {"type": "string"}, "traffic_percent": {"type": "integer", "default": 10}}})
);

// ═══════════════════════════════════════════════════════
// Category: Git Enhanced (~12 tools)
// ═══════════════════════════════════════════════════════

define_tool!(ChangelogGenerator, "generate_changelog",
    "Generate structured changelog from git history",
    json!({"type": "object", "properties": {"from": {"type": "string"}, "to": {"type": "string", "default": "HEAD"}}})
);

define_tool!(BranchComparer, "compare_branches",
    "Compare two branches and list file-level diffs",
    json!({"type": "object", "properties": {"base": {"type": "string"}, "head": {"type": "string"}}})
);

define_tool!(BisectRunner, "bisect_run",
    "Run automated git bisect with test command",
    json!({"type": "object", "properties": {"good": {"type": "string"}, "bad": {"type": "string"}, "test_cmd": {"type": "string"}}})
);

define_tool!(ReleaseTagger, "create_release_tag",
    "Create annotated release tag with version bump",
    json!({"type": "object", "properties": {"version": {"type": "string"}, "message": {"type": "string"}}})
);

// ═══════════════════════════════════════════════════════
// Category: Documentation (~10 tools)
// ═══════════════════════════════════════════════════════

define_tool!(DocstringGenerator, "generate_docstrings",
    "Auto-generate Rust doc comments for public API",
    json!({"type": "object", "properties": {"file": {"type": "string"}}})
);

define_tool!(ArchitectureDoc, "document_architecture",
    "Generate architecture documentation from code structure",
    json!({"type": "object", "properties": {"output": {"type": "string", "default": "ARCHITECTURE.md"}}})
);

define_tool!(TutorialCreator, "create_tutorial",
    "Generate usage tutorial from code examples",
    json!({"type": "object", "properties": {"module": {"type": "string"}, "output": {"type": "string"}}})
);

// ═══════════════════════════════════════════════════════
// Category: AI Assisted (~10 tools)
// ═══════════════════════════════════════════════════════

define_tool!(CodeExplainer, "code_explainer",
    "Explain complex code with plain language",
    json!({"type": "object", "properties": {"code": {"type": "string"}, "language": {"type": "string"}}})
);

define_tool!(CommitMsgGenerator, "commit_message_generator",
    "Generate conventional commit messages from code diff",
    json!({"type": "object", "properties": {"diff": {"type": "string"}}})
);

define_tool!(EffortEstimator, "effort_estimator",
    "Estimate implementation effort for a feature/task",
    json!({"type": "object", "properties": {"description": {"type": "string"}}})
);

// ═══════════════════════════════════════════════════════
// Category: Testing (~6 tools)
// ═══════════════════════════════════════════════════════

define_tool!(FuzzTester, "fuzz_testing",
    "Generate and run fuzz tests for a given target",
    json!({"type": "object", "properties": {"target": {"type": "string"}, "duration_s": {"type": "integer", "default": 60}}})
);

define_tool!(ApiContractTester, "api_contract_test",
    "Validate API responses against OpenAPI/JSON Schema contract",
    json!({"type": "object", "properties": {"spec": {"type": "string"}, "endpoint": {"type": "string"}}})
);

// ═══════════════════════════════════════════════════════
// Category: Database (~6 tools)
// ═══════════════════════════════════════════════════════

define_tool!(QueryAnalyzer, "analyze_queries",
    "Analyze SQL queries for performance issues",
    json!({"type": "object", "properties": {"query": {"type": "string"}}})
);

define_tool!(ErdGenerator, "generate_erd",
    "Generate Entity Relationship Diagram from database schema",
    json!({"type": "object", "properties": {"database_url": {"type": "string"}}})
);

// ═══════════════════════════════════════════════════════
// Category: Performance (~5 tools)
// ═══════════════════════════════════════════════════════

define_tool!(BottleneckDetector, "bottleneck_detector",
    "Detect performance bottlenecks using profiling data",
    json!({"type": "object", "properties": {"profile": {"type": "string"}}})
);

define_tool!(BenchmarkRunner, "benchmark_runner",
    "Run benchmarks and compare against baseline",
    json!({"type": "object", "properties": {"target": {"type": "string"}, "baseline": {"type": "string"}}})
);

/// 注册所有批量工具到 Registry
pub fn register_batch_tools(registry: &mut crate::tool::Registry) {
    let tools: Vec<Box<dyn crate::tool::Tool>> = vec![
        // Code Intelligence
        Box::new(DeadCodeDetector::new()),
        Box::new(ComplexityAnalyzer::new()),
        Box::new(DuplicateFinder::new()),
        Box::new(SolidChecker::new()),
        Box::new(CouplingCalculator::new()),
        // Security
        Box::new(DependencyAudit::new()),
        Box::new(ComplianceCheck::new()),
        Box::new(LicenseChecker::new()),
        Box::new(AccessControlAuditor::new()),
        // DevOps
        Box::new(CiPipelineRunner::new()),
        Box::new(HealthCheckRunner::new()),
        Box::new(DockerBuildRunner::new()),
        Box::new(CanaryDeployer::new()),
        // Git Enhanced
        Box::new(ChangelogGenerator::new()),
        Box::new(BranchComparer::new()),
        Box::new(BisectRunner::new()),
        Box::new(ReleaseTagger::new()),
        // Documentation
        Box::new(DocstringGenerator::new()),
        Box::new(ArchitectureDoc::new()),
        Box::new(TutorialCreator::new()),
        // AI Assisted
        Box::new(CodeExplainer::new()),
        Box::new(CommitMsgGenerator::new()),
        Box::new(EffortEstimator::new()),
        // Testing
        Box::new(FuzzTester::new()),
        Box::new(ApiContractTester::new()),
        // Database
        Box::new(QueryAnalyzer::new()),
        Box::new(ErdGenerator::new()),
        // Performance
        Box::new(BottleneckDetector::new()),
        Box::new(BenchmarkRunner::new()),
    ];

    for tool in tools {
        tracing::info!(target: "tool", "Registering batch tool: {}", tool.name());
        registry.insert_tool(tool);
    }
    tracing::info!(target: "tool", "Batch tools registered: 29 tools across 8 categories");
}
