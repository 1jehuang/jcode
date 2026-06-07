//! 知识图谱构建器 — 对标 Understand-Anything (5K⭐)
//!
//! 将代码库转化为结构化知识图谱:
//!   Node: file/function/class/module
//!   Edge: calls/imports/inherits/contains
//!
//! 输出: JSON 图 + 依赖分析 + 可视化查询

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};
use serde::{Serialize, Deserialize};
use tracing::info;

static GRAPH: OnceLock<KnowledgeGraph> = OnceLock::new();

pub fn global() -> &'static KnowledgeGraph {
    GRAPH.get_or_init(KnowledgeGraph::default)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphNode {
    pub id: String,
    pub name: String,
    pub kind: NodeKind,       // file | function | struct | trait | module
    pub file: String,         // source file path
    pub line: Option<usize>,
    pub metadata: HashMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum NodeKind {
    File, Function, Struct, Trait, Module, Impl, Enum,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum EdgeKind {
    Calls,      // function A calls function B
    Imports,    // file A imports module B
    Contains,   // module A contains struct B
    DependsOn,  // crate A depends on crate B
    Implements, // struct A implements trait B
}

#[derive(Debug)]
pub struct KnowledgeGraph {
    pub nodes: RwLock<HashMap<String, GraphNode>>,
    pub edges: RwLock<Vec<GraphEdge>>,
}

impl Default for KnowledgeGraph {
    fn default() -> Self {
        Self {
            nodes: RwLock::new(HashMap::new()),
            edges: RwLock::new(Vec::new()),
        }
    }
}

impl KnowledgeGraph {
    /// 从 Rust 源码文件构建知识图谱
    pub async fn build_from_file(&self, file_path: &str, content: &str) {
        let file_id = file_path.replace(['/', '\\', '.'], "_");
        let mut nodes = self.nodes.write().unwrap();
        let mut edges = self.edges.write().unwrap();

        // File node
        nodes.insert(file_id.clone(), GraphNode {
            id: file_id.clone(), name: file_path.to_string(),
            kind: NodeKind::File, file: file_path.to_string(),
            line: None, metadata: HashMap::new(),
        });

        // Extract functions
        let fn_re = regex::Regex::new(r"(?m)^\s*(?:pub\s+)?(?:async\s+)?fn\s+(\w+)").unwrap();
        for (i, cap) in fn_re.captures_iter(content).enumerate() {
            let fn_name = cap[1].to_string();
            let fn_id = format!("{}::{}", file_id, fn_name);

            // Find line number
            let line = content[..cap.get(0).unwrap().start()]
                .chars().filter(|&c| c == '\n').count() + 1;

            nodes.insert(fn_id.clone(), GraphNode {
                id: fn_id.clone(), name: fn_name.clone(),
                kind: NodeKind::Function, file: file_path.to_string(),
                line: Some(line), metadata: HashMap::new(),
            });

            // Edge: file contains function
            edges.push(GraphEdge {
                from: file_id.clone(), to: fn_id, kind: EdgeKind::Contains,
            });
        }

        // Extract structs
        let struct_re = regex::Regex::new(r"(?m)^\s*(?:pub\s+)?struct\s+(\w+)").unwrap();
        for cap in struct_re.captures_iter(content) {
            let name = cap[1].to_string();
            let id = format!("{}::{}", file_id, name);
            nodes.insert(id.clone(), GraphNode {
                id: id.clone(), name: name.clone(),
                kind: NodeKind::Struct, file: file_path.to_string(),
                line: None, metadata: HashMap::new(),
            });
            edges.push(GraphEdge { from: file_id.clone(), to: id, kind: EdgeKind::Contains });
        }

        // Extract traits
        let trait_re = regex::Regex::new(r"(?m)^\s*(?:pub\s+)?trait\s+(\w+)").unwrap();
        for cap in trait_re.captures_iter(content) {
            let name = cap[1].to_string();
            let id = format!("{}::{}", file_id, name);
            nodes.insert(id.clone(), GraphNode {
                id: id.clone(), name,
                kind: NodeKind::Trait, file: file_path.to_string(),
                line: None, metadata: HashMap::new(),
            });
            edges.push(GraphEdge { from: file_id.clone(), to: id, kind: EdgeKind::Contains });
        }

        // Extract use/import statements as edges
        let use_re = regex::Regex::new(r"(?m)^\s*use\s+(crate::[\w:]+)").unwrap();
        for cap in use_re.captures_iter(content) {
            let import_path = cap[1].to_string();
            edges.push(GraphEdge {
                from: file_id.clone(),
                to: import_path.replace("crate::", "crate_"),
                kind: EdgeKind::Imports,
            });
        }
    }

    /// 扫描整个工作区构建知识图谱
    pub async fn build_workspace(&self, root: &str) -> usize {
        let root_path = PathBuf::from(root);
        let mut count = 0;

        // Walk src/ directory
        let src = root_path.join("src");
        if let Ok(entries) = std::fs::read_dir(&src) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() { continue; }
                if path.extension().map_or(true, |e| e != "rs") { continue; }
                let rel = path.strip_prefix(&root_path).unwrap_or(&path);
                if let Ok(content) = std::fs::read_to_string(&path) {
                    self.build_from_file(&rel.display().to_string(), &content).await;
                    count += 1;
                }
            }
        }

        // Walk crates/ as well
        let crates_dir = root_path.join("crates");
        self.walk_dir(&crates_dir, &root_path, &mut count).await;

        info!("🧠 KnowledgeGraph: {} nodes, {} edges from {}+ files",
            self.nodes.read().unwrap().len(),
            self.edges.read().unwrap().len(),
            count);
        count
    }

    async fn walk_dir(&self, dir: &PathBuf, root: &PathBuf, count: &mut usize) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && !path.file_name().unwrap_or_default().to_string_lossy().starts_with('.') {
                self.walk_dir(&path, root, count).await;
            } else if path.extension().map_or(false, |e| e == "rs") {
                let rel = path.strip_prefix(root).unwrap_or(&path);
                if let Ok(content) = std::fs::read_to_string(&path) {
                    self.build_from_file(&rel.display().to_string(), &content).await;
                    *count += 1;
                }
            }
        }
    }

    /// 查询: 谁依赖谁?
    pub fn find_dependents(&self, node_name: &str) -> Vec<String> {
        self.edges.read().unwrap().iter()
            .filter(|e| e.to.contains(node_name))
            .map(|e| e.from.clone())
            .collect()
    }

    /// 查询: 从 A 到 B 的最短路径
    pub fn shortest_path(&self, from: &str, to: &str) -> Option<Vec<String>> {
        let nodes = self.nodes.read().unwrap();
        let edges = self.edges.read().unwrap();
        let start = nodes.keys().find(|k| k.contains(from))?.clone();
        let target = nodes.keys().find(|k| k.contains(to))?.clone();

        let mut visited = HashSet::new();
        let mut queue = std::collections::VecDeque::new();
        let mut parent: HashMap<String, String> = HashMap::new();

        queue.push_back(start.clone());
        visited.insert(start.clone());

        while let Some(current) = queue.pop_front() {
            if current == target {
                let mut path = vec![target.clone()];
                let mut cur = target;
                while let Some(p) = parent.get(&cur) {
                    path.push(p.clone());
                    cur = p.clone();
                }
                path.reverse();
                return Some(path);
            }

            for edge in edges.iter().filter(|e| e.from == current) {
                if !visited.contains(&edge.to) {
                    visited.insert(edge.to.clone());
                    parent.insert(edge.to.clone(), current.clone());
                    queue.push_back(edge.to.clone());
                }
            }
        }
        None
    }

    /// 导出为 JSON（可用于可视化）
    pub fn export_json(&self) -> String {
        let nodes: Vec<&GraphNode> = self.nodes.read().unwrap().values().collect();
        let edges: Vec<&GraphEdge> = self.edges.read().unwrap().iter().collect();
        serde_json::json!({ "nodes": nodes, "edges": edges }).to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_build_from_content() {
        let graph = KnowledgeGraph::default();
        graph.build_from_file("src/test.rs", "pub fn hello() {}\npub struct Foo;\npub trait Bar;\nuse crate::other;").await;

        let nodes = graph.nodes.read().unwrap();
        assert!(nodes.keys().any(|k| k.contains("hello")));
        assert!(nodes.keys().any(|k| k.contains("Foo")));
        assert!(nodes.keys().any(|k| k.contains("Bar")));

        let edges = graph.edges.read().unwrap();
        assert!(edges.iter().any(|e| e.kind == EdgeKind::Imports));
    }

    #[test]
    fn test_shortest_path() {
        let graph = KnowledgeGraph::default();
        let mut nodes = graph.nodes.write().unwrap();
        let mut edges = graph.edges.write().unwrap();

        nodes.insert("a".into(), GraphNode { id: "a".into(), name: "a".into(), kind: NodeKind::File, file: "".into(), line: None, metadata: HashMap::new() });
        nodes.insert("b".into(), GraphNode { id: "b".into(), name: "b".into(), kind: NodeKind::File, file: "".into(), line: None, metadata: HashMap::new() });
        nodes.insert("c".into(), GraphNode { id: "c".into(), name: "c".into(), kind: NodeKind::File, file: "".into(), line: None, metadata: HashMap::new() });

        edges.push(GraphEdge { from: "a".into(), to: "b".into(), kind: EdgeKind::Calls });
        edges.push(GraphEdge { from: "b".into(), to: "c".into(), kind: EdgeKind::Calls });

        let path = graph.shortest_path("a", "c");
        assert!(path.is_some());
        assert_eq!(path.unwrap().len(), 3);
    }
}
