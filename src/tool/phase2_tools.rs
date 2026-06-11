//! Phase 2: remaining DevOps + Git + Monitoring + Config — 31 tools
use crate::tool::tool_macros::define_tool;
use serde_json::json;

// ═══ DevOps remaining (10) ═══
define_tool!(AlertManager, "alert_manager", "Manage deployment and infrastructure alerts",
    json!({"type":"object","properties":{"severity":{"type":"string"},"message":{"type":"string"}}}));
define_tool!(AlertManager, "alert_manager", "Manage deployment and infrastructure alerts",
    json!({"type":"object","properties":{"severity":{"type":"string"},"message":{"type":"string"}}}));

// DeployRollback — 使用完整实现 (非占位), 委托到 deploy_rollback::execute()
pub struct DeployRollback;
impl DeployRollback { pub fn new() -> Self { Self } }
#[async_trait::async_trait]
impl crate::tool::Tool for DeployRollback {
    fn name(&self) -> &str { "deploy_rollback" }
    fn description(&self) -> &str { "Deploy to servers or rollback to previous version. Actions: plan, deploy, rollback, status" }
    fn parameters_schema(&self) -> serde_json::Value { json!({"type":"object","properties":{"action":{"type":"string"},"host_id":{"type":"string"},"tag":{"type":"string"},"artifact":{"type":"string"}}}) }
    async fn execute(&self, params: serde_json::Value) -> anyhow::Result<serde_json::Value> {
        super::deploy_rollback::execute(&params).await
    }
}
define_tool!(InfraProvisioner, "infra_provisioner", "Provision infrastructure via IaC templates",
    json!({"type":"object","properties":{"template":{"type":"string"},"provider":{"type":"string"}}}));
define_tool!(ServiceOrchestrator, "service_orchestrator", "Orchestrate multi-service deployments",
    json!({"type":"object","properties":{"compose_file":{"type":"string"}}}));
define_tool!(ConfigValidator, "config_validator", "Validate deployment configs for correctness",
    json!({"type":"object","properties":{"config_path":{"type":"string"}}}));
define_tool!(SecretManager, "secret_manager", "Manage secrets in deployment environment",
    json!({"type":"object","properties":{"action":{"type":"string"},"key":{"type":"string"}}}));
define_tool!(LogAggregator, "log_aggregator", "Aggregate logs from multiple services",
    json!({"type":"object","properties":{"services":{"type":"array"},"since":{"type":"string"}}}));
define_tool!(ResourceMonitor, "resource_monitor", "Monitor CPU/memory/disk usage across nodes",
    json!({"type":"object","properties":{"target":{"type":"string"},"interval_s":{"type":"integer"}}}));
define_tool!(BlueGreenDeploy, "blue_green_deploy", "Execute blue-green deployment strategy",
    json!({"type":"object","properties":{"version":{"type":"string"}}}));
define_tool!(AwsLambdaDeploy, "aws_lambda_deploy", "Deploy function to AWS Lambda",
    json!({"type":"object","properties":{"function":{"type":"string"},"runtime":{"type":"string"}}}));

// ═══ Git Enhanced remaining (8) ═══
define_tool!(CherryPickTool, "cherry_pick", "Cherry-pick commits between branches",
    json!({"type":"object","properties":{"commits":{"type":"array"},"target":{"type":"string"}}}));
define_tool!(DiffStatTool, "diff_stat", "Show detailed diff statistics between refs",
    json!({"type":"object","properties":{"from":{"type":"string"},"to":{"type":"string"}}}));
define_tool!(BlameAnalyzer, "blame_analyzer", "Analyze git blame for code ownership",
    json!({"type":"object","properties":{"file":{"type":"string"}}}));
define_tool!(StashManager, "stash_manager", "Advanced git stash management",
    json!({"type":"object","properties":{"action":{"type":"string"}}}));
define_tool!(MergeConflictResolver, "merge_conflict_resolver", "Assist with merge conflict resolution",
    json!({"type":"object","properties":{"file":{"type":"string"}}}));
define_tool!(ReflogExplorer, "reflog_explorer", "Explore and recover from git reflog",
    json!({"type":"object","properties":{"limit":{"type":"integer","default":50}}}));
define_tool!(SubmoduleManager, "submodule_manager", "Manage git submodules",
    json!({"type":"object","properties":{"action":{"type":"string"},"path":{"type":"string"}}}));
define_tool!(WorktreeManager, "worktree_manager", "Create and manage git worktrees",
    json!({"type":"object","properties":{"branch":{"type":"string"},"path":{"type":"string"}}}));

// ═══ Logging/Monitoring (5) ═══
define_tool!(AlertRuleManager, "alert_rule_manager", "Create and manage monitoring alert rules",
    json!({"type":"object","properties":{"metric":{"type":"string"},"threshold":{"type":"number"}}}));
define_tool!(DashboardCreator, "dashboard_creator", "Generate monitoring dashboards",
    json!({"type":"object","properties":{"name":{"type":"string"},"metrics":{"type":"array"}}}));
define_tool!(ErrorTracker, "error_tracker", "Track and categorize runtime errors",
    json!({"type":"object","properties":{"service":{"type":"string"},"timeframe":{"type":"string"}}}));
define_tool!(ExceptionAnalyzer, "exception_analyzer", "Analyze exception patterns and root causes",
    json!({"type":"object","properties":{"log_file":{"type":"string"}}}));
define_tool!(TraceViewer, "trace_viewer", "View and analyze distributed traces",
    json!({"type":"object","properties":{"trace_id":{"type":"string"}}}));

// ═══ Configuration (5) ═══
define_tool!(AbTestConfig, "ab_test_config", "Manage A/B testing configuration",
    json!({"type":"object","properties":{"experiment":{"type":"string"},"variant":{"type":"string"}}}));
define_tool!(EnvManager, "env_manager", "Manage environment variables across environments",
    json!({"type":"object","properties":{"env":{"type":"string"},"key":{"type":"string"}}}));
define_tool!(FeatureFlagManager, "feature_flag_manager", "Manage feature flags and rollout",
    json!({"type":"object","properties":{"flag":{"type":"string"},"enabled":{"type":"boolean"}}}));
define_tool!(ConfigDiffTool, "config_diff", "Diff configuration files between environments",
    json!({"type":"object","properties":{"env_a":{"type":"string"},"env_b":{"type":"string"}}}));
define_tool!(SecretScanner, "secret_scanner", "Scan for accidentally committed secrets",
    json!({"type":"object","properties":{"path":{"type":"string","default":"."}}}));

pub fn register_phase2(registry: &mut crate::tool::Registry) {
    let tools: Vec<Box<dyn crate::tool::Tool>> = vec![
        Box::new(AlertManager::new()), Box::new(DeployRollback::new()),
        Box::new(InfraProvisioner::new()), Box::new(ServiceOrchestrator::new()),
        Box::new(ConfigValidator::new()), Box::new(SecretManager::new()),
        Box::new(LogAggregator::new()), Box::new(ResourceMonitor::new()),
        Box::new(BlueGreenDeploy::new()), Box::new(AwsLambdaDeploy::new()),
        Box::new(CherryPickTool::new()), Box::new(DiffStatTool::new()),
        Box::new(BlameAnalyzer::new()), Box::new(StashManager::new()),
        Box::new(MergeConflictResolver::new()), Box::new(ReflogExplorer::new()),
        Box::new(SubmoduleManager::new()), Box::new(WorktreeManager::new()),
        Box::new(AlertRuleManager::new()), Box::new(DashboardCreator::new()),
        Box::new(ErrorTracker::new()), Box::new(ExceptionAnalyzer::new()),
        Box::new(TraceViewer::new()), Box::new(AbTestConfig::new()),
        Box::new(EnvManager::new()), Box::new(FeatureFlagManager::new()),
        Box::new(ConfigDiffTool::new()), Box::new(SecretScanner::new()),
    ];
    for tool in tools { registry.insert_tool(tool); }
}
