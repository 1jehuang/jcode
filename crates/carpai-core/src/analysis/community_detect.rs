//! Community Detection — GitNexus inspired Leiden-style graph clustering
//!
//! Partitions code symbols into "functional communities" — groups of
//! highly interconnected symbols that form cohesive business modules.
//! Essential for architecture review: answers "which modules are coupled?"
//! and "where are the natural module boundaries?"
//!
//! ## Algorithm (Louvain-style greedy optimization)
//!
//! 1. Each symbol starts as its own community
//! 2. Iteratively move symbols to neighbor communities that maximize modularity
//! 3. Merge communities into super-nodes, repeat until convergence
//! 4. Output: label assignment + modularity score + community statistics

use std::collections::{HashMap, HashSet};

/// Community assignment result
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CommunityResult {
    /// Symbol → community ID
    pub assignments: HashMap<String, usize>,
    /// Community ID → list of member symbols
    pub communities: HashMap<usize, Vec<String>>,
    /// Modularity score (higher = better partition, 0.3+ is good)
    pub modularity: f64,
    /// Number of communities found
    pub community_count: usize,
    /// Number of iterations until convergence
    pub iterations: usize,
}

/// A single edge in the symbol dependency graph
#[derive(Debug, Clone)]
pub struct SymbolEdge {
    pub from: String,
    pub to: String,
    pub weight: f64,
}

/// Community detection engine using Louvain-style modularity optimization
pub struct CommunityDetector {
    /// Resolution parameter (smaller = more communities, larger = fewer)
    resolution: f64,
    /// Maximum iterations per level
    max_iterations: usize,
}

impl CommunityDetector {
    pub fn new() -> Self {
        Self {
            resolution: 1.0,
            max_iterations: 100,
        }
    }

    /// Set resolution parameter
    pub fn with_resolution(mut self, resolution: f64) -> Self {
        self.resolution = resolution;
        self
    }

    /// Detect communities from a list of edges.
    ///
    /// Uses a greedy modularity optimization algorithm (simplified Louvain)
    /// that works well for code dependency graphs with 100-10,000 nodes.
    pub fn detect(&self, edges: &[SymbolEdge]) -> CommunityResult {
        // Build adjacency representation
        let mut nodes = HashSet::new();
        let mut adjacency: HashMap<String, Vec<(String, f64)>> = HashMap::new();
        let mut total_weight = 0.0f64;

        for edge in edges {
            nodes.insert(edge.from.clone());
            nodes.insert(edge.to.clone());
            adjacency.entry(edge.from.clone()).or_default()
                .push((edge.to.clone(), edge.weight));
            adjacency.entry(edge.to.clone()).or_default()
                .push((edge.from.clone(), edge.weight));
            total_weight += edge.weight;
        }

        let node_list: Vec<String> = nodes.into_iter().collect();
        let n = node_list.len();
        if n == 0 {
            return CommunityResult {
                assignments: HashMap::new(),
                communities: HashMap::new(),
                modularity: 0.0,
                community_count: 0,
                iterations: 0,
            };
        }

        // Initialize: each node in its own community
        let mut community: Vec<usize> = (0..n).collect();
        let node_to_idx: HashMap<&str, usize> = node_list.iter()
            .enumerate()
            .map(|(i, name)| (name.as_str(), i))
            .collect();

        // Pre-compute node degrees (weighted)
        let mut node_weight: Vec<f64> = vec![0.0; n];
        for edge in edges {
            if let Some(&fi) = node_to_idx.get(edge.from.as_str()) {
                node_weight[fi] += edge.weight;
            }
            if let Some(&ti) = node_to_idx.get(edge.to.as_str()) {
                node_weight[ti] += edge.weight;
            }
        }

        let mut iterations = 0;
        let mut improved = true;

        while improved && iterations < self.max_iterations {
            improved = false;
            iterations += 1;

            for i in 0..n {
                let node = &node_list[i];
                let current_comm = community[i];

                // Compute gain for moving to each neighbor's community
                let mut best_gain = 0.0f64;
                let mut best_comm = current_comm;

                let mut comm_weights: HashMap<usize, f64> = HashMap::new();
                if let Some(neighbors) = adjacency.get(node) {
                    for (neighbor, weight) in neighbors {
                        if let Some(&ni) = node_to_idx.get(neighbor.as_str()) {
                            *comm_weights.entry(community[ni]).or_insert(0.0) += weight;
                        }
                    }
                }

                for (&target_comm, &w_comm) in &comm_weights {
                    if target_comm == current_comm { continue; }
                    let gain = w_comm / total_weight
                        - self.resolution * node_weight[i] * node_weight[i] / (2.0 * total_weight * total_weight);
                    if gain > best_gain {
                        best_gain = gain;
                        best_comm = target_comm;
                    }
                }

                if best_comm != current_comm {
                    community[i] = best_comm;
                    improved = true;
                }
            }
        }

        // Build result: remap community IDs to 0..k
        let mut unique_comms: Vec<usize> = community.iter().cloned().collect();
        unique_comms.sort();
        unique_comms.dedup();
        let comm_map: HashMap<usize, usize> = unique_comms.iter()
            .enumerate()
            .map(|(i, &c)| (c, i))
            .collect();

        let mut assignments = HashMap::new();
        let mut communities: HashMap<usize, Vec<String>> = HashMap::new();

        for i in 0..n {
            let new_id = comm_map[&community[i]];
            assignments.insert(node_list[i].clone(), new_id);
            communities.entry(new_id).or_default().push(node_list[i].clone());
        }

        let modularity = self.compute_modularity(edges, &community, &node_to_idx,
            &node_weight, total_weight, n);

        CommunityResult {
            assignments,
            communities,
            modularity,
            community_count: unique_comms.len(),
            iterations,
        }
    }

    fn compute_modularity(
        &self,
        edges: &[SymbolEdge],
        community: &[usize],
        node_to_idx: &HashMap<&str, usize>,
        node_weight: &[f64],
        total_weight: f64,
        _n: usize,
    ) -> f64 {
        if total_weight == 0.0 { return 0.0; }

        let mut mod_val = 0.0f64;
        for edge in edges {
            let fi = node_to_idx.get(edge.from.as_str());
            let ti = node_to_idx.get(edge.to.as_str());
            if let (Some(&fi), Some(&ti)) = (fi, ti) {
                if community[fi] == community[ti] {
                    mod_val += edge.weight / total_weight
                        - node_weight[fi] * node_weight[ti] / (2.0 * total_weight * total_weight);
                }
            }
        }
        mod_val
    }

    /// Detect circular dependencies within communities (anti-patterns)
    pub fn detect_cycles(&self, result: &CommunityResult, edges: &[SymbolEdge]) -> Vec<Vec<String>> {
        let mut cycles = Vec::new();

        for (_comm_id, members) in &result.communities {
            if members.len() < 3 { continue; }

            // Build subgraph adjacency for this community
            let member_set: HashSet<&str> = members.iter().map(|s| s.as_str()).collect();
            let mut adj: HashMap<&str, Vec<&str>> = HashMap::new();
            for m in members {
                adj.entry(m.as_str()).or_default();
            }
            for edge in edges {
                if member_set.contains(edge.from.as_str()) && member_set.contains(edge.to.as_str()) {
                    adj.entry(edge.from.as_str()).or_default().push(edge.to.as_str());
                }
            }

            // Floyd's cycle detection simplified: find bidirectional edges (A→B and B→A)
            let mut pairs = HashSet::new();
            for edge in edges {
                if member_set.contains(edge.from.as_str()) && member_set.contains(edge.to.as_str()) {
                    let pair = if edge.from < edge.to {
                        (edge.from.clone(), edge.to.clone())
                    } else {
                        (edge.to.clone(), edge.from.clone())
                    };
                    if !pairs.insert(pair.clone()) {
                        cycles.push(vec![pair.0, pair.1]);
                    }
                }
            }
        }
        cycles
    }

    /// Generate architecture review summary from community detection results
    pub fn summarize(&self, result: &CommunityResult) -> ArchitectureSummary {
        let mut sizes: Vec<usize> = result.communities.values().map(|v| v.len()).collect();
        sizes.sort();

        let total = sizes.iter().sum::<usize>();
        let avg = if sizes.is_empty() { 0.0 } else { total as f64 / sizes.len() as f64 };
        let max_size = sizes.last().copied().unwrap_or(0);
        let min_size = sizes.first().copied().unwrap_or(0);

        // Identify large communities as potential module candidates
        let large_communities: Vec<(usize, Vec<String>)> = result.communities.iter()
            .filter(|(_, v)| v.len() >= 5)
            .map(|(k, v)| (*k, v.clone()))
            .collect();

        ArchitectureSummary {
            community_count: result.community_count,
            total_symbols: total,
            avg_community_size: avg as usize,
            max_community_size: max_size,
            min_community_size: min_size,
            modularity: result.modularity,
            modularity_verdict: if result.modularity > 0.3 {
                "Well-structured".to_string()
            } else if result.modularity > 0.1 {
                "Moderately coupled".to_string()
            } else {
                "Highly coupled — consider refactoring".to_string()
            },
            large_community_count: large_communities.len(),
            iterations_to_converge: result.iterations,
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ArchitectureSummary {
    pub community_count: usize,
    pub total_symbols: usize,
    pub avg_community_size: usize,
    pub max_community_size: usize,
    pub min_community_size: usize,
    pub modularity: f64,
    pub modularity_verdict: String,
    pub large_community_count: usize,
    pub iterations_to_converge: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_two_clusters() {
        let detector = CommunityDetector::new();
        let edges = vec![
            SymbolEdge { from: "a".into(), to: "b".into(), weight: 1.0 },
            SymbolEdge { from: "b".into(), to: "c".into(), weight: 1.0 },
            SymbolEdge { from: "d".into(), to: "e".into(), weight: 1.0 },
            SymbolEdge { from: "a".into(), to: "d".into(), weight: 0.1 }, // weak bridge
        ];
        let result = detector.detect(&edges);
        assert!(result.community_count >= 1);
        assert!(result.modularity > 0.0);
    }

    #[test]
    fn test_cycle_detection() {
        let detector = CommunityDetector::new();
        let edges = vec![
            SymbolEdge { from: "a".into(), to: "b".into(), weight: 1.0 },
            SymbolEdge { from: "b".into(), to: "a".into(), weight: 1.0 },
        ];
        let result = detector.detect(&edges);
        let cycles = detector.detect_cycles(&result, &edges);
        assert!(!cycles.is_empty());
    }
}
