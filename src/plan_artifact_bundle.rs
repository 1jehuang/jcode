//! Plan Artifact Bundle — 原子性保存全部 Plan 产物
//!
//! 对标 deepseek-carp 的 PlanArtifactBundle::save_all() — 一键保存5个文件

use std::collections::HashMap;
use std::path::Path;

/// Plan 产物集合 — 一次生成，原子保存
#[derive(Debug, Clone, Default)]
pub struct PlanArtifactBundle {
    pub architecture_mmd: String,
    pub data_flow_mmd: String,
    pub openapi_json: String,
    pub ui_html: Option<String>,
    pub ui_pptx: Option<String>,
    /// 额外产物（扩展用）
    pub extras: HashMap<String, String>,
}

impl PlanArtifactBundle {
    /// 创建空 bundle
    pub fn new() -> Self {
        Self::default()
    }

    /// 一键保存全部产物到指定目录
    ///
    /// # Arguments
    /// * `output_dir` — 输出目录（如 ".carpai/designs"）
    /// * `prefix` — 文件名前缀（如 "sprint_22_feature_x"）
    ///
    /// # Returns
    /// * 保存的文件路径列表
    pub fn save_all(&self, output_dir: &Path, prefix: &str) -> Result<Vec<String>, std::io::Error> {
        use std::fs;

        fs::create_dir_all(output_dir)?;

        let mut saved = Vec::new();

        // 1. 架构图
        if !self.architecture_mmd.is_empty() {
            let path = output_dir.join(format!("{}_architecture.mmd", prefix));
            fs::write(&path, &self.architecture_mmd)?;
            saved.push(path.to_string_lossy().to_string());
        }

        // 2. 数据流图
        if !self.data_flow_mmd.is_empty() {
            let path = output_dir.join(format!("{}_data_flow.mmd", prefix));
            fs::write(&path, &self.data_flow_mmd)?;
            saved.push(path.to_string_lossy().to_string());
        }

        // 3. API Schema
        if !self.openapi_json.is_empty() {
            let path = output_dir.join(format!("{}_openapi.json", prefix));
            fs::write(&path, &self.openapi_json)?;
            saved.push(path.to_string_lossy().to_string());
        }

        // 4. UI HTML（零依赖）
        if let Some(ref html) = self.ui_html {
            let path = output_dir.join(format!("{}_ui.html", prefix));
            fs::write(&path, html)?;
            saved.push(path.to_string_lossy().to_string());
        }

        // 5. UI PPTX
        if let Some(ref pptx) = self.ui_pptx {
            let path = output_dir.join(format!("{}_ui.pptx", prefix));
            fs::write(&path, pptx)?;
            saved.push(path.to_string_lossy().to_string());
        }

        // 6. 额外产物
        for (name, content) in &self.extras {
            let path = output_dir.join(format!("{}_{}", prefix, name));
            fs::write(&path, content)?;
            saved.push(path.to_string_lossy().to_string());
        }

        Ok(saved)
    }

    /// 从 DesignRing 输出创建 bundle
    pub fn from_design_output(
        architecture: String,
        data_flow: String,
        api: String,
        ui_files: Vec<String>, // 文件路径列表
    ) -> Self {
        let mut bundle = Self::new();
        bundle.architecture_mmd = architecture;
        bundle.data_flow_mmd = data_flow;
        bundle.openapi_json = api;

        // 读取 UI 文件内容（如果存在）
        for ui_path in ui_files {
            if let Ok(content) = std::fs::read_to_string(&ui_path) {
                if ui_path.ends_with(".html") {
                    bundle.ui_html = Some(content);
                } else if ui_path.ends_with(".pptx") {
                    bundle.ui_pptx = Some(content);
                }
            }
        }

        bundle
    }

    /// 生成 openspec_plan_prompt — 指示 AI 产出 5 个文件的 prompt 模板
    pub fn openspec_plan_prompt(requirement: &str) -> String {
        format!(
            r#"Given the requirement below, generate a complete software design specification.
            
Requirement: {}

Please produce exactly 5 artifacts:

1. **architecture.mmd** — System architecture as Mermaid flowchart with subgraphs for:
   - Frontend layer (components, state management)
   - Backend layer (APIs, services, database)
   - Infrastructure layer (deployment, caching, queues)

2. **data_flow.mmd** — Data flow as Mermaid sequence diagram showing:
   - User interactions
   - API request/response cycles
   - Database queries and async events

3. **openapi.json** — OpenAPI 3.0 specification with:
   - All endpoints (paths, methods, parameters)
   - Request/response schemas
   - Authentication and error responses

4. **ui.html** — Zero-dependency HTML prototype with:
   - CSS in <style> tag (no external files)
   - JavaScript in <script> tag (no npm packages)
   - Responsive layout using flexbox/grid

5. **report.pptx** — Executive summary structure (markdown outline) with:
   - Problem statement
   - Solution overview
   - Technical highlights
   - Risk assessment

Output each artifact wrapped in markdown code fences with filename comments."#,
            requirement
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn test_save_all_creates_files() {
        let dir = tempdir().unwrap();
        let bundle = PlanArtifactBundle {
            architecture_mmd: "graph TD\nA-->B".into(),
            data_flow_mmd: "sequenceDiagram\nA->>B: msg".into(),
            openapi_json: r#"{"openapi": "3.0.0"}"#.into(),
            ui_html: Some("<html><body>UI</body></html>".into()),
            ui_pptx: None,
            extras: HashMap::new(),
        };

        let saved = bundle.save_all(dir.path(), "test_feature").unwrap();
        assert_eq!(saved.len(), 4);
        
        // 验证文件存在
        assert!(dir.path().join("test_feature_architecture.mmd").exists());
        assert!(dir.path().join("test_feature_data_flow.mmd").exists());
        assert!(dir.path().join("test_feature_openapi.json").exists());
        assert!(dir.path().join("test_feature_ui.html").exists());
    }

    #[test]
    fn test_openspec_plan_prompt() {
        let prompt = PlanArtifactBundle::openspec_plan_prompt("Build a todo app");
        assert!(prompt.contains("architecture.mmd"));
        assert!(prompt.contains("data_flow.mmd"));
        assert!(prompt.contains("openapi.json"));
        assert!(prompt.contains("ui.html"));
        assert!(prompt.contains("report.pptx"));
    }
}
