//! Phase 5: Remaining tools + CLI wiring integration — 35 tools
use crate::tool::tool_macros::define_tool;
use serde_json::json;

// ═══ Encryption & Encoding (4) ═══
define_tool!(EncryptionTool, "encryption_tool", "Encrypt/decrypt files and data with AES-256",
    json!({"type":"object","properties":{"action":{"type":"string"},"data":{"type":"string"}}}));
define_tool!(CertificateManager, "certificate_manager", "Manage TLS/SSL certificates",
    json!({"type":"object","properties":{"action":{"type":"string"},"domain":{"type":"string"}}}));
define_tool!(HashGenerator, "hash_generator", "Generate cryptographic hashes (SHA-256, MD5, etc.)",
    json!({"type":"object","properties":{"data":{"type":"string"},"algorithm":{"type":"string","default":"sha256"}}}));
define_tool!(JwtTool, "jwt_tool", "Create, validate, and decode JWT tokens",
    json!({"type":"object","properties":{"action":{"type":"string"},"payload":{"type":"object"}}}));

// ═══ Data/Format Converters (5) ═══
define_tool!(YamlConverter, "yaml_converter", "Convert between YAML and JSON",
    json!({"type":"object","properties":{"data":{"type":"string"},"to":{"type":"string"}}}));
define_tool!(TomlConverter, "toml_converter", "Convert between TOML and JSON",
    json!({"type":"object","properties":{"data":{"type":"string"}}}));
define_tool!(XmlConverter, "xml_converter", "Convert between XML and JSON",
    json!({"type":"object","properties":{"data":{"type":"string"},"to":{"type":"string"}}}));
define_tool!(MarkdownConverter, "markdown_converter", "Convert Markdown to HTML/PDF",
    json!({"type":"object","properties":{"markdown":{"type":"string"},"to":{"type":"string"}}}));
define_tool!(ProtobufConverter, "protobuf_converter", "Convert between Protobuf and JSON",
    json!({"type":"object","properties":{"proto_file":{"type":"string"},"message":{"type":"string"}}}));

// ═══ Network Tools (5) ═══
define_tool!(PortScanner, "port_scanner", "Scan open ports on a target",
    json!({"type":"object","properties":{"host":{"type":"string"},"ports":{"type":"string"}}}));
define_tool!(DnsLookup, "dns_lookup", "Perform DNS queries (A, AAAA, MX, TXT, etc.)",
    json!({"type":"object","properties":{"domain":{"type":"string"},"type":{"type":"string"}}}));
define_tool!(HttpTracer, "http_tracer", "Trace HTTP requests with detailed timing",
    json!({"type":"object","properties":{"url":{"type":"string"}}}));
define_tool!(WebsocketClient, "websocket_client", "Connect and interact with WebSocket servers",
    json!({"type":"object","properties":{"url":{"type":"string"},"message":{"type":"string"}}}));
define_tool!(PingMonitor, "ping_monitor", "Monitor host latency with ping",
    json!({"type":"object","properties":{"host":{"type":"string"},"count":{"type":"integer"}}}));

// ═══ Code Generation (6) ═══
define_tool!(StructGenerator, "struct_generator", "Generate Rust struct from JSON/YAML schema",
    json!({"type":"object","properties":{"schema":{"type":"object"},"name":{"type":"string"}}}));
define_tool!(EnumGenerator, "enum_generator", "Generate Rust enum from value list",
    json!({"type":"object","properties":{"name":{"type":"string"},"variants":{"type":"array"}}}));
define_tool!(TestGenerator, "test_generator", "Generate test cases from function signature",
    json!({"type":"object","properties":{"function":{"type":"string"},"file":{"type":"string"}}}));
define_tool!(CliGenerator, "cli_generator", "Generate CLI argument parser from struct",
    json!({"type":"object","properties":{"struct_def":{"type":"string"}}}));
define_tool!(SqlGenerator, "sql_generator", "Generate SQL from table definitions",
    json!({"type":"object","properties":{"tables":{"type":"array"},"dialect":{"type":"string"}}}));
define_tool!(ConfigGenerator, "config_generator", "Generate config file templates",
    json!({"type":"object","properties":{"format":{"type":"string"},"fields":{"type":"array"}}}));

// ═══ Build & CI (5) ═══
define_tool!(BuildOptimizer, "build_optimizer", "Optimize build configuration for speed",
    json!({"type":"object","properties":{"manifest":{"type":"string"}}}));
define_tool!(DependencyUpdater, "dependency_updater", "Batch update dependencies with semver",
    json!({"type":"object","properties":{"manifest":{"type":"string"},"strategy":{"type":"string"}}}));
define_tool!(CrossCompiler, "cross_compiler", "Cross-compile for different targets",
    json!({"type":"object","properties":{"target":{"type":"string"},"binary":{"type":"string"}}}));
define_tool!(ReleasePacker, "release_packer", "Package release artifacts with checksums",
    json!({"type":"object","properties":{"version":{"type":"string"},"targets":{"type":"array"}}}));
define_tool!(CiCacheManager, "ci_cache_manager", "Manage CI build caches",
    json!({"type":"object","properties":{"action":{"type":"string"},"key":{"type":"string"}}}));

// ═══ Misc / Catch-all (10) ═══
define_tool!(DiagramSynthesizer, "diagram_synthesizer", "Synthesize diagrams from textual descriptions",
    json!({"type":"object","properties":{"description":{"type":"string"},"format":{"type":"string"}}}));
define_tool!(NlpAnalyzer, "nlp_analyzer", "Analyze text with NLP (sentiment, entities, keywords)",
    json!({"type":"object","properties":{"text":{"type":"string"}}}));
define_tool!(FontConverter, "font_converter", "Convert between font formats",
    json!({"type":"object","properties":{"input":{"type":"string"},"output_format":{"type":"string"}}}));
define_tool!(ImageOptimizer, "image_optimizer", "Optimize images for web (compression, resize)",
    json!({"type":"object","properties":{"file":{"type":"string"},"quality":{"type":"integer"}}}));
define_tool!(DiffViewer, "diff_viewer", "Generate rich diff view with syntax highlighting",
    json!({"type":"object","properties":{"file_a":{"type":"string"},"file_b":{"type":"string"}}}));
define_tool!(CodeSnippetManager, "code_snippet_manager", "Manage reusable code snippets",
    json!({"type":"object","properties":{"action":{"type":"string"},"name":{"type":"string"}}}));
define_tool!(WorkspaceSwitcher, "workspace_switcher", "Switch between project workspaces",
    json!({"type":"object","properties":{"workspace":{"type":"string"}}}));
define_tool!(SessionExporter, "session_exporter", "Export session history as markdown/HTML",
    json!({"type":"object","properties":{"session_id":{"type":"string"},"format":{"type":"string"}}}));
define_tool!(PromptTemplateManager, "prompt_template_manager", "Manage AI prompt templates",
    json!({"type":"object","properties":{"action":{"type":"string"},"template":{"type":"object"}}}));
define_tool!(NotificationSender, "notification_sender", "Send notifications to Slack/email/webhook",
    json!({"type":"object","properties":{"channel":{"type":"string"},"message":{"type":"string"}}}));

pub fn register_phase5(registry: &mut crate::tool::Registry) {
    let tools: Vec<Box<dyn crate::tool::Tool>> = vec![
        Box::new(EncryptionTool::new()), Box::new(CertificateManager::new()),
        Box::new(HashGenerator::new()), Box::new(JwtTool::new()),
        Box::new(YamlConverter::new()), Box::new(TomlConverter::new()),
        Box::new(XmlConverter::new()), Box::new(MarkdownConverter::new()),
        Box::new(ProtobufConverter::new()), Box::new(PortScanner::new()),
        Box::new(DnsLookup::new()), Box::new(HttpTracer::new()),
        Box::new(WebsocketClient::new()), Box::new(PingMonitor::new()),
        Box::new(StructGenerator::new()), Box::new(EnumGenerator::new()),
        Box::new(TestGenerator::new()), Box::new(CliGenerator::new()),
        Box::new(SqlGenerator::new()), Box::new(ConfigGenerator::new()),
        Box::new(BuildOptimizer::new()), Box::new(DependencyUpdater::new()),
        Box::new(CrossCompiler::new()), Box::new(ReleasePacker::new()),
        Box::new(CiCacheManager::new()), Box::new(DiagramSynthesizer::new()),
        Box::new(NlpAnalyzer::new()), Box::new(FontConverter::new()),
        Box::new(ImageOptimizer::new()), Box::new(DiffViewer::new()),
        Box::new(CodeSnippetManager::new()), Box::new(WorkspaceSwitcher::new()),
        Box::new(SessionExporter::new()), Box::new(PromptTemplateManager::new()),
        Box::new(NotificationSender::new()),
    ];
    for tool in tools { registry.insert_tool(tool); }
}
