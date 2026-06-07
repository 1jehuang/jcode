//! Phase 4: Collaboration + Testing + Database + Performance remaining — 32 tools
use crate::tool::tool_macros::define_tool;
use serde_json::json;

// ═══ Collaboration (8) ═══
define_tool!(ApprovalWorkflow, "approval_workflow", "Manage code review approval workflows",
    json!({"type":"object","properties":{"pr_number":{"type":"integer"},"action":{"type":"string"}}}));
define_tool!(ChangeRequestTool, "change_request", "Create and track formal change requests",
    json!({"type":"object","properties":{"title":{"type":"string"},"description":{"type":"string"}}}));
define_tool!(CodeSharing, "code_sharing", "Share code snippets with team members",
    json!({"type":"object","properties":{"code":{"type":"string"},"recipients":{"type":"array"}}}));
define_tool!(CommentThread, "comment_thread", "Manage threaded comments on code reviews",
    json!({"type":"object","properties":{"file":{"type":"string"},"line":{"type":"integer"}}}));
define_tool!(DecisionLogger, "decision_logger", "Log architecture/design decisions (ADR)",
    json!({"type":"object","properties":{"title":{"type":"string"},"context":{"type":"string"}}}));
define_tool!(PairProgramming, "pair_programming", "Facilitate pair programming sessions",
    json!({"type":"object","properties":{"session_id":{"type":"string"},"partner":{"type":"string"}}}));
define_tool!(KnowledgeBase, "knowledge_base", "Query and update team knowledge base",
    json!({"type":"object","properties":{"query":{"type":"string"}}}));
define_tool!(MeetingNotes, "meeting_notes", "Generate structured meeting notes from transcript",
    json!({"type":"object","properties":{"transcript":{"type":"string"}}}));

// ═══ Testing remaining (4) ═══
define_tool!(ChaosTester, "chaos_testing", "Run chaos engineering experiments",
    json!({"type":"object","properties":{"target":{"type":"string"},"experiment":{"type":"string"}}}));
define_tool!(LoadTester, "load_tester", "Run load/stress tests against endpoints",
    json!({"type":"object","properties":{"url":{"type":"string"},"rps":{"type":"integer"},"duration_s":{"type":"integer"}}}));
define_tool!(SnapshotTester, "snapshot_tester", "Run snapshot tests and compare outputs",
    json!({"type":"object","properties":{"test_file":{"type":"string"}}}));
define_tool!(RegressionRunner, "regression_runner", "Run regression test suite with diff reports",
    json!({"type":"object","properties":{"suite":{"type":"string"},"baseline":{"type":"string"}}}));

// ═══ Database remaining (4) ═══
define_tool!(DatabaseBackup, "backup_database", "Backup database with compression",
    json!({"type":"object","properties":{"database_url":{"type":"string"},"output":{"type":"string"}}}));
define_tool!(DataValidator, "data_validator", "Validate data integrity and constraints",
    json!({"type":"object","properties":{"table":{"type":"string"},"rules":{"type":"array"}}}));
define_tool!(MigrationGenerator, "migration_generator", "Generate database migration scripts",
    json!({"type":"object","properties":{"from_schema":{"type":"string"},"to_schema":{"type":"string"}}}));
define_tool!(SchemaComparer, "schema_compare", "Compare database schemas between environments",
    json!({"type":"object","properties":{"env_a":{"type":"string"},"env_b":{"type":"string"}}}));

// ═══ Performance remaining (3) ═══
define_tool!(CpuProfiler, "cpu_profiler", "Profile CPU usage and find hot paths",
    json!({"type":"object","properties":{"binary":{"type":"string"},"duration_s":{"type":"integer"}}}));
define_tool!(MemoryProfiler, "memory_profiler", "Profile memory allocation patterns",
    json!({"type":"object","properties":{"binary":{"type":"string"}}}));
define_tool!(IoAnalyzer, "io_analyzer", "Analyze disk I/O patterns and bottlenecks",
    json!({"type":"object","properties":{"path":{"type":"string"}}}));

// ═══ Project Management (7) ═══
define_tool!(BacklogManager, "backlog_manager", "Manage product backlog and priorities",
    json!({"type":"object","properties":{"action":{"type":"string"},"item":{"type":"object"}}}));
define_tool!(BurndownChart, "burndown_chart", "Generate sprint burndown chart",
    json!({"type":"object","properties":{"sprint_id":{"type":"string"}}}));
define_tool!(DependencyMapper, "dependency_mapper", "Map task dependencies and critical path",
    json!({"type":"object","properties":{"tasks":{"type":"array"}}}));
define_tool!(SprintPlannerTool, "sprint_planner_tool", "Plan sprint capacity and task allocation",
    json!({"type":"object","properties":{"team":{"type":"array"},"velocity":{"type":"integer"}}}));
define_tool!(RiskAssessor, "risk_assessor", "Assess project risks and mitigation strategies",
    json!({"type":"object","properties":{"project":{"type":"string"}}}));
define_tool!(RoadmapGenerator, "roadmap_generator", "Generate visual project roadmap",
    json!({"type":"object","properties":{"milestones":{"type":"array"}}}));
define_tool!(VelocityTracker, "velocity_tracker", "Track team velocity over sprints",
    json!({"type":"object","properties":{"team":{"type":"string"},"sprints":{"type":"integer"}}}));

pub fn register_phase4(registry: &mut crate::tool::Registry) {
    let tools: Vec<Box<dyn crate::tool::Tool>> = vec![
        Box::new(ApprovalWorkflow::new()), Box::new(ChangeRequestTool::new()),
        Box::new(CodeSharing::new()), Box::new(CommentThread::new()),
        Box::new(DecisionLogger::new()), Box::new(PairProgramming::new()),
        Box::new(KnowledgeBase::new()), Box::new(MeetingNotes::new()),
        Box::new(ChaosTester::new()), Box::new(LoadTester::new()),
        Box::new(SnapshotTester::new()), Box::new(RegressionRunner::new()),
        Box::new(DatabaseBackup::new()), Box::new(DataValidator::new()),
        Box::new(MigrationGenerator::new()), Box::new(SchemaComparer::new()),
        Box::new(CpuProfiler::new()), Box::new(MemoryProfiler::new()),
        Box::new(IoAnalyzer::new()), Box::new(BacklogManager::new()),
        Box::new(BurndownChart::new()), Box::new(DependencyMapper::new()),
        Box::new(SprintPlannerTool::new()), Box::new(RiskAssessor::new()),
        Box::new(RoadmapGenerator::new()), Box::new(VelocityTracker::new()),
    ];
    for tool in tools { registry.insert_tool(tool); }
}
