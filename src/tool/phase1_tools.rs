//! Phase 1: API Network + remaining Code Intelligence — 28 tools
use crate::tool::tool_macros::define_tool;
use serde_json::json;

// ═══ API Network (10) ═══
define_tool!(ApiMockServer, "api_mock_server", "Spin up a mock HTTP server for testing",
    json!({"type":"object","properties":{"port":{"type":"integer","default":3000},"responses":{"type":"array"}}}));
define_tool!(ApiTester, "api_tester", "Test API endpoints with request/response validation",
    json!({"type":"object","properties":{"url":{"type":"string"},"method":{"type":"string","default":"GET"}}}));
define_tool!(AuthTokenManager, "auth_token_manager", "Manage OAuth2/JWT tokens for API auth",
    json!({"type":"object","properties":{"action":{"type":"string","enum":["get","refresh","revoke"]}}}));
define_tool!(ContractValidator, "contract_validator", "Validate API responses against OpenAPI/JSON Schema",
    json!({"type":"object","properties":{"spec":{"type":"string"},"response":{"type":"object"}}}));
define_tool!(EndpointDiscovery, "endpoint_discovery", "Discover API endpoints from OpenAPI spec",
    json!({"type":"object","properties":{"spec_url":{"type":"string"}}}));
define_tool!(ApiRateLimiter, "api_rate_limiter", "Configure API rate limiting policies",
    json!({"type":"object","properties":{"endpoint":{"type":"string"},"rpm":{"type":"integer"}}}));
define_tool!(WebhookTester, "webhook_tester", "Send and verify webhook payloads",
    json!({"type":"object","properties":{"url":{"type":"string"},"payload":{"type":"object"}}}));
define_tool!(GrpcClient, "grpc_client", "Call gRPC services with reflection support",
    json!({"type":"object","properties":{"address":{"type":"string"},"service":{"type":"string"}}}));
define_tool!(SseClient, "sse_client", "Connect to Server-Sent Events stream",
    json!({"type":"object","properties":{"url":{"type":"string"}}}));
define_tool!(GraphqlExplorer, "graphql_explorer", "Explore and query GraphQL APIs",
    json!({"type":"object","properties":{"endpoint":{"type":"string"},"query":{"type":"string"}}}));

// ═══ Code Intelligence remaining (10) ═══
define_tool!(CallGraphBuilder, "build_call_graph", "Build function call graph for code navigation",
    json!({"type":"object","properties":{"entry":{"type":"string"}}}));
define_tool!(DependencyGraph, "dependency_graph", "Visualize crate/module dependency graph",
    json!({"type":"object","properties":{"depth":{"type":"integer","default":3}}}));
define_tool!(TypeFlowAnalyzer, "type_flow_analyzer", "Analyze type inference flow through code",
    json!({"type":"object","properties":{"function":{"type":"string"}}}));
define_tool!(UnusedImportFinder, "find_unused_imports", "Find and report unused imports",
    json!({"type":"object","properties":{"path":{"type":"string","default":"."}}}));
define_tool!(CyclomaticComplexity, "cyclomatic_complexity", "Calculate cyclomatic complexity per function",
    json!({"type":"object","properties":{"file":{"type":"string"}}}));
define_tool!(CodeSmellDetector, "code_smell_detector", "Detect code smells (god class, long method, etc.)",
    json!({"type":"object","properties":{"path":{"type":"string","default":"src"}}}));
define_tool!(TestCoverageAnalyzer, "test_coverage_analyzer", "Analyze test coverage gaps",
    json!({"type":"object","properties":{"module":{"type":"string"}}}));
define_tool!(MutationScore, "mutation_score", "Calculate mutation testing score",
    json!({"type":"object","properties":{"target":{"type":"string"}}}));
define_tool!(TechnicalDebtCalc, "technical_debt_calculator", "Quantify technical debt in codebase",
    json!({"type":"object","properties":{"path":{"type":"string","default":"."}}}));
define_tool!(RefactorSuggester, "refactor_suggester", "Suggest refactoring opportunities",
    json!({"type":"object","properties":{"file":{"type":"string"}}}));

/// Phase 1 batch registration
pub fn register_phase1(registry: &mut crate::tool::Registry) {
    let tools: Vec<Box<dyn crate::tool::Tool>> = vec![
        Box::new(ApiMockServer::new()), Box::new(ApiTester::new()),
        Box::new(AuthTokenManager::new()), Box::new(ContractValidator::new()),
        Box::new(EndpointDiscovery::new()), Box::new(ApiRateLimiter::new()),
        Box::new(WebhookTester::new()), Box::new(GrpcClient::new()),
        Box::new(SseClient::new()), Box::new(GraphqlExplorer::new()),
        Box::new(CallGraphBuilder::new()), Box::new(DependencyGraph::new()),
        Box::new(TypeFlowAnalyzer::new()), Box::new(UnusedImportFinder::new()),
        Box::new(CyclomaticComplexity::new()), Box::new(CodeSmellDetector::new()),
        Box::new(TestCoverageAnalyzer::new()), Box::new(MutationScore::new()),
        Box::new(TechnicalDebtCalc::new()), Box::new(RefactorSuggester::new()),
    ];
    for tool in tools { registry.insert_tool(tool); }
}
