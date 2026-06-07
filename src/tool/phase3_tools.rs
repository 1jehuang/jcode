//! Phase 3: Documentation + AI Assisted remaining + File Ops + Utilities + Learning — 33 tools
use crate::tool::tool_macros::define_tool;
use serde_json::json;

// ═══ Documentation remaining (7) ═══
define_tool!(ContributingGuide, "create_contributing_guide", "Generate CONTRIBUTING.md for open-source projects",
    json!({"type":"object","properties":{"project":{"type":"string"},"output":{"type":"string"}}}));
define_tool!(CommentExtractor, "extract_comments", "Extract and organize code comments",
    json!({"type":"object","properties":{"file":{"type":"string"}}}));
define_tool!(ApiDocGenerator, "api_doc_generator", "Generate API documentation from annotations",
    json!({"type":"object","properties":{"crate_manifest":{"type":"string"}}}));
define_tool!(ReadmeUpdater, "readme_updater", "Update README with latest changes",
    json!({"type":"object","properties":{"repo":{"type":"string"}}}));
define_tool!(MermaidGenerator, "mermaid_generator", "Generate Mermaid.js diagrams from code",
    json!({"type":"object","properties":{"type":{"type":"string","enum":["class","sequence","er"]}}}));
define_tool!(ChangelogUpdater, "changelog_updater", "Update CHANGELOG.md from conventional commits",
    json!({"type":"object","properties":{"version":{"type":"string"}}}));
define_tool!(LicenseGenerator, "license_generator", "Generate LICENSE file from SPDX identifier",
    json!({"type":"object","properties":{"spdx":{"type":"string","default":"MIT"}}}));

// ═══ AI Assisted remaining (7) ═══
define_tool!(CodeTranslator, "code_translator", "Translate code between programming languages",
    json!({"type":"object","properties":{"source":{"type":"string"},"from":{"type":"string"},"to":{"type":"string"}}}));
define_tool!(BugFinder, "bug_finder", "Find potential bugs using static analysis patterns",
    json!({"type":"object","properties":{"file":{"type":"string"}}}));
define_tool!(FeatureSuggester, "feature_suggester", "Suggest features based on codebase analysis",
    json!({"type":"object","properties":{"area":{"type":"string"}}}));
define_tool!(CodeReviewCompanion, "code_review_companion", "Assist with code review comments",
    json!({"type":"object","properties":{"diff":{"type":"string"}}}));
define_tool!(NamingSuggester, "naming_suggester", "Suggest better names for variables/functions",
    json!({"type":"object","properties":{"code":{"type":"string"}}}));
define_tool!(CodeFormatter, "code_formatter", "Format code to project style guide",
    json!({"type":"object","properties":{"file":{"type":"string"},"style":{"type":"string"}}}));
define_tool!(CodeLinter, "code_linter", "Run linter with project-specific rules",
    json!({"type":"object","properties":{"file":{"type":"string"},"rules":{"type":"array"}}}));

// ═══ File Operations (5) ═══
define_tool!(AutoFixLint, "auto_fix_lint", "Auto-fix lint warnings in source files",
    json!({"type":"object","properties":{"file":{"type":"string"}}}));
define_tool!(CreateTemplate, "create_template", "Create file from template with variable substitution",
    json!({"type":"object","properties":{"template":{"type":"string"},"vars":{"type":"object"}}}));
define_tool!(ExtractFunction, "extract_function", "Extract selected code into a new function",
    json!({"type":"object","properties":{"file":{"type":"string"},"start":{"type":"integer"},"end":{"type":"integer"}}}));
define_tool!(FindReferences, "find_references", "Find all references to a symbol across codebase",
    json!({"type":"object","properties":{"symbol":{"type":"string"},"path":{"type":"string"}}}));
define_tool!(FileOrganizer, "file_organizer", "Organize files by convention (move, rename, sort)",
    json!({"type":"object","properties":{"path":{"type":"string"},"convention":{"type":"string"}}}));

// ═══ Utilities (4) ═══
define_tool!(Base64Encoder, "base64_encoder", "Encode/decode Base64 data",
    json!({"type":"object","properties":{"action":{"type":"string","enum":["encode","decode"]},"data":{"type":"string"}}}));
define_tool!(ColorPicker, "color_picker", "Convert between color formats (hex, rgb, hsl)",
    json!({"type":"object","properties":{"color":{"type":"string"},"format":{"type":"string"}}}));
define_tool!(CsvProcessor, "csv_processor", "Process and transform CSV data",
    json!({"type":"object","properties":{"file":{"type":"string"},"operation":{"type":"string"}}}));
define_tool!(JsonFormatterTool, "json_formatter", "Format/validate/transform JSON data",
    json!({"type":"object","properties":{"data":{"type":"object"},"action":{"type":"string"}}}));

// ═══ Learning/Knowledge (7) ═══
define_tool!(AntiPatternDetector, "anti_pattern_detector", "Detect common anti-patterns in code",
    json!({"type":"object","properties":{"path":{"type":"string","default":"src"}}}));
define_tool!(BestPracticesChecker, "best_practices_checker", "Check code against best practices",
    json!({"type":"object","properties":{"language":{"type":"string"},"strictness":{"type":"string"}}}));
define_tool!(CodebaseExplorer, "codebase_explorer", "Interactive codebase exploration guide",
    json!({"type":"object","properties":{"path":{"type":"string"},"depth":{"type":"integer"}}}));
define_tool!(CompatibilityChecker, "compatibility_checker", "Check compatibility across versions/platforms",
    json!({"type":"object","properties":{"from_ver":{"type":"string"},"to_ver":{"type":"string"}}}));
define_tool!(DeprecationChecker, "deprecation_checker", "Find usages of deprecated APIs",
    json!({"type":"object","properties":{"path":{"type":"string"}}}));
define_tool!(PatternMatcher, "pattern_matcher", "Match code patterns across the codebase",
    json!({"type":"object","properties":{"pattern":{"type":"string"},"language":{"type":"string"}}}));
define_tool!(CodebaseMetrics, "codebase_metrics", "Collect and report codebase health metrics",
    json!({"type":"object","properties":{"path":{"type":"string","default":"."}}}));

pub fn register_phase3(registry: &mut crate::tool::Registry) {
    let tools: Vec<Box<dyn crate::tool::Tool>> = vec![
        Box::new(ContributingGuide::new()), Box::new(CommentExtractor::new()),
        Box::new(ApiDocGenerator::new()), Box::new(ReadmeUpdater::new()),
        Box::new(MermaidGenerator::new()), Box::new(ChangelogUpdater::new()),
        Box::new(LicenseGenerator::new()), Box::new(CodeTranslator::new()),
        Box::new(BugFinder::new()), Box::new(FeatureSuggester::new()),
        Box::new(CodeReviewCompanion::new()), Box::new(NamingSuggester::new()),
        Box::new(CodeFormatter::new()), Box::new(CodeLinter::new()),
        Box::new(AutoFixLint::new()), Box::new(CreateTemplate::new()),
        Box::new(ExtractFunction::new()), Box::new(FindReferences::new()),
        Box::new(FileOrganizer::new()), Box::new(Base64Encoder::new()),
        Box::new(ColorPicker::new()), Box::new(CsvProcessor::new()),
        Box::new(JsonFormatterTool::new()), Box::new(AntiPatternDetector::new()),
        Box::new(BestPracticesChecker::new()), Box::new(CodebaseExplorer::new()),
        Box::new(CompatibilityChecker::new()), Box::new(DeprecationChecker::new()),
        Box::new(PatternMatcher::new()), Box::new(CodebaseMetrics::new()),
    ];
    for tool in tools { registry.insert_tool(tool); }
}
