//! Tool Call Repair — 4-round validation before execution
//!
//! Inspired by Reasonix's approach: before sending tool calls to execution,
//! run them through 4 rounds of validation to prevent cache-busting failures:
//!
//! 1. **JSON Format** — Verify parameters are valid JSON, fix common issues
//! 2. **Parameter Completeness** — Check all required fields are present
//! 3. **Duplicate Detection** — Same tool + params already executed this turn?
//! 4. **Truncation Repair** — Handle JSON truncated by token limits
//!
//! Each round can either pass, fix & pass, or fail with a diagnostic.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::RwLock;

/// Result of the 4-round validation pipeline
#[derive(Debug, Clone)]
pub struct RepairResult {
    /// Whether the tool call is valid for execution
    pub valid: bool,
    /// Original tool name
    pub tool_name: String,
    /// Repaired parameters JSON
    pub parameters: serde_json::Value,
    /// Round-by-round diagnostics
    pub round_results: Vec<RoundResult>,
    /// Total repair time in microseconds
    pub repair_time_us: u64,
}

/// Result of a single validation round
#[derive(Debug, Clone)]
pub struct RoundResult {
    pub round: u8,
    pub passed: bool,
    pub was_repaired: bool,
    pub message: String,
}

/// Tool call repair engine — 4+1 round validation
pub struct ToolCallRepair {
    /// Track executed tool calls (tool_name + params hash) for dedup
    executed_calls: Arc<RwLock<HashSet<(String, String)>>>,
    /// Stats: total calls validated
    calls_total: AtomicU64,
    /// Stats: calls that needed repair (any round)
    calls_repaired: AtomicU64,
    /// Stats: calls fixed by LLM (round 5)
    calls_llm_repaired: AtomicU64,
}

impl ToolCallRepair {
    pub fn new() -> Self {
        Self {
            executed_calls: Arc::new(RwLock::new(HashSet::new())),
            calls_total: AtomicU64::new(0),
            calls_repaired: AtomicU64::new(0),
            calls_llm_repaired: AtomicU64::new(0),
        }
    }

    pub async fn total_calls(&self) -> u64 { self.calls_total.load(Ordering::Relaxed) }
    pub async fn total_repaired(&self) -> u64 { self.calls_repaired.load(Ordering::Relaxed) }
    pub async fn total_llm_repaired(&self) -> u64 { self.calls_llm_repaired.load(Ordering::Relaxed) }

    /// Run the full 4-round (+ LLM round 5) validation pipeline
    pub async fn repair(&self, tool_name: &str, params_str: &str) -> RepairResult {
        self.calls_total.fetch_add(1, Ordering::Relaxed);
        let start = Instant::now();
        let mut round_results = Vec::new();
        let mut valid = true;
        let mut repaired_params = params_str.to_string();

        // Round 1: JSON Format Validation
        let (r1_pass, r1_fix) = self.round1_json_format(&mut repaired_params);
        round_results.push(RoundResult {
            round: 1, passed: r1_pass, was_repaired: r1_fix,
            message: if r1_pass {
                if r1_fix { "JSON format repaired (missing closing brace)".into() }
                else { "Valid JSON format".into() }
            } else { "Invalid JSON format".into() },
        });
        if !r1_pass { valid = false; }

        // Try to parse as JSON
        let mut params_value: serde_json::Value = if valid {
            match serde_json::from_str(&repaired_params) {
                Ok(v) => v,
                Err(e) => {
                    valid = false;
                    let _ = valid;
                    round_results.push(RoundResult {
                        round: 1, passed: false, was_repaired: false,
                        message: format!("JSON parse error: {}", e),
                    });
                    return RepairResult {
                        valid: false, tool_name: tool_name.to_string(),
                        parameters: serde_json::Value::Null,
                        round_results, repair_time_us: start.elapsed().as_micros() as u64,
                    };
                }
            }
        } else { serde_json::Value::Null };

        // Round 2: Parameter Completeness
        if valid {
            let (r2_pass, r2_fix) = self.round2_parameter_completeness(tool_name, &mut params_value);
            round_results.push(RoundResult {
                round: 2, passed: r2_pass, was_repaired: r2_fix,
                message: if r2_pass {
                    if r2_fix { "Missing optional fields filled with defaults".into() }
                    else { "All required parameters present".into() }
                } else { "Missing required parameters".into() },
            });
            if !r2_pass { valid = false; }
        }

        // Round 3: Duplicate Detection
        if valid {
            let params_hash = self.compute_params_hash(tool_name, &params_value);
            let (r3_pass, _) = self.round3_duplicate_detection(tool_name, &params_hash).await;
            round_results.push(RoundResult {
                round: 3, passed: r3_pass, was_repaired: false,
                message: if r3_pass { "No duplicate detected".into() }
                else { format!("Duplicate call: {}({}) already executed this turn", tool_name, &params_hash[..8.min(params_hash.len())]) },
            });
            if !r3_pass { valid = false; }
        }

        // Round 4: Truncation Repair
        if valid {
            let (r4_pass, r4_fix) = self.round4_truncation_repair(&mut params_value);
            round_results.push(RoundResult {
                round: 4, passed: r4_pass, was_repaired: r4_fix,
                message: if r4_pass {
                    if r4_fix { "Truncation repaired: dangling fields stripped".into() }
                    else { "No truncation detected".into() }
                } else { "Irrecoverable truncation".into() },
            });
            if !r4_pass { valid = false; }
        }

        // 🔗 Round 5: LLM-Assisted Repair (Reasonix 99%+ path)
        // If rules 1-4 all failed, try LLM repair before giving up.
        // This is the key to pushing cache hit rate from 90% → 99%.
        if !valid {
            self.calls_llm_repaired.fetch_add(1, Ordering::Relaxed);
            if let Some(llm_result) = self.llm_repair(
                tool_name,
                &repaired_params,
                &round_results.iter()
                    .map(|r| r.message.as_str())
                    .collect::<Vec<_>>()
                    .join(" | "),
                None, // auto-detect endpoint
            ).await {
                round_results.extend(llm_result.round_results);
                return RepairResult {
                    valid: llm_result.valid,
                    tool_name: llm_result.tool_name,
                    parameters: llm_result.parameters,
                    round_results,
                    repair_time_us: start.elapsed().as_micros() as u64,
                };
            }
        }

        RepairResult {
            valid,
            tool_name: tool_name.to_string(),
            parameters: params_value,
            round_results,
            repair_time_us: start.elapsed().as_micros() as u64,
        }
    }

    /// Round 1: JSON Format — add missing closing brace/bracket
    fn round1_json_format(&self, params: &mut String) -> (bool, bool) {
        let trimmed = params.trim();
        if trimmed.is_empty() {
            *params = "{}".to_string();
            return (true, true);
        }
        // Check for basic JSON structure
        let has_open = trimmed.contains('{') || trimmed.contains('[');
        let has_close = trimmed.contains('}') || trimmed.contains(']');
        if !has_open && !has_close {
            // Plain text → wrap in quotes
            *params = format!("\"{}\"", trimmed.trim_matches('"'));
            return (true, true);
        }
        // Count braces
        let opens = trimmed.matches('{').count();
        let closes = trimmed.matches('}').count();
        if opens > closes {
            // Repair: add missing closing braces
            for _ in 0..(opens - closes) {
                params.push('}');
            }
            return (true, true);
        }
        if opens == closes {
            return (true, false);
        }
        // More closes than opens → malformed
        (false, false)
    }

    /// Round 2: Parameter Completeness
    fn round2_parameter_completeness(&self, tool_name: &str, params: &mut serde_json::Value) -> (bool, bool) {
        match params {
            serde_json::Value::Object(map) => {
                // Check for common required fields by tool type
                if tool_name.contains("read") || tool_name.contains("write") || tool_name.contains("edit") {
                    if !map.contains_key("path") && !map.contains_key("file_path") {
                        return (false, false); // file ops need a path
                    }
                }
                if tool_name.contains("search") {
                    if !map.contains_key("query") && !map.contains_key("pattern") {
                        return (false, false); // search needs a query
                    }
                }
                (true, false)
            }
            serde_json::Value::Null => {
                *params = serde_json::json!({});
                (true, true) // empty params → empty object
            }
            _ => (true, false), // non-object values pass through
        }
    }

    /// Round 3: Duplicate Detection
    async fn round3_duplicate_detection(&self, tool_name: &str, params_hash: &str) -> (bool, bool) {
        let executed = self.executed_calls.read().await;
        if executed.contains(&(tool_name.to_string(), params_hash.to_string())) {
            return (false, false);
        }
        (true, false)
    }

    /// Round 4: Truncation Repair
    fn round4_truncation_repair(&self, params: &mut serde_json::Value) -> (bool, bool) {
        match params {
            serde_json::Value::Object(map) => {
                // Check for fields that end abruptly (suggesting truncation)
                let mut repaired = false;
                let mut to_remove = Vec::new();
                for (key, val) in map.iter() {
                    if let serde_json::Value::String(s) = val {
                        if s.ends_with('|') || s.ends_with("\\\n") || s.ends_with("...") {
                            to_remove.push(key.clone());
                        }
                    }
                }
                for key in to_remove {
                    map.remove(&key);
                    repaired = true;
                }
                (true, repaired)
            }
            _ => (true, false),
        }
    }

    /// Mark a tool call as executed (for dedup tracking)
    pub async fn mark_executed(&self, tool_name: &str, params: &serde_json::Value) {
        let hash = self.compute_params_hash(tool_name, params);
        self.executed_calls.write().await.insert((tool_name.to_string(), hash));
    }

    /// Clear executed calls (call at the start of each agent turn)
    pub async fn clear_executed(&self) {
        self.executed_calls.write().await.clear();
    }

    fn compute_params_hash(&self, tool_name: &str, params: &serde_json::Value) -> String {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        tool_name.hash(&mut hasher);
        params.to_string().hash(&mut hasher);
        format!("{:x}", hasher.finish())
    }

    /// LLM-assisted repair: when rule-based validation fails (rounds 1-4),
    /// fall back to an LLM call to fix the tool call.
    ///
    /// This mirrors Reasonix's approach: if a tool call is malformed,
    /// ask a secondary LLM to repair it before giving up.
    ///
    /// # Arguments
    /// * `tool_name` - Original tool name
    /// * `params_str` - Raw params string that failed validation
    /// * `error_description` - What went wrong (from round diagnostics)
    /// * `api_endpoint` - OpenAI-compatible endpoint to call for repair
    ///
    /// # Returns
    /// * `None` if LLM repair fails or is unavailable
    /// * `Some(RepairResult)` with the LLM-repaired parameters
    pub async fn llm_repair(
        &self,
        tool_name: &str,
        params_str: &str,
        error_description: &str,
        api_endpoint: Option<&str>,
    ) -> Option<RepairResult> {
        let endpoint = api_endpoint.unwrap_or("http://localhost:11434/v1/chat/completions");
        let prompt = format!(
            "Fix this malformed tool call and return ONLY valid JSON.\n\n\
             Tool: {}\nError: {}\nRaw params: {}\n\n\
             Return ONLY the fixed JSON parameters, no explanation.",
            tool_name, error_description, params_str
        );

        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(15))
            .build().ok()?;

        let body = serde_json::json!({
            "model": "qwen2.5-coder:7b",
            "messages": [
                {"role": "system", "content": "You fix malformed JSON tool calls. Return ONLY valid JSON."},
                {"role": "user", "content": prompt}
            ],
            "max_tokens": 1024,
            "temperature": 0.1,
        });

        let resp = client.post(endpoint).json(&body).send().await.ok()?;
        let json: serde_json::Value = resp.json().await.ok()?;
        let text = json["choices"][0]["message"]["content"].as_str()?;

        // Extract JSON from response (handle code blocks)
        let cleaned = if text.contains("```json") {
            text.split("```json").nth(1)?
                .split("```").next()?
                .trim()
        } else if text.contains("```") {
            text.split("```").nth(1)?
                .split("```").next()?
                .trim()
        } else {
            text.trim()
        };

        let params: serde_json::Value = serde_json::from_str(cleaned).ok()?;
        let start = std::time::Instant::now();

        Some(RepairResult {
            valid: true,
            tool_name: tool_name.to_string(),
            parameters: params,
            round_results: vec![RoundResult {
                round: 5,
                passed: true,
                was_repaired: true,
                message: format!("LLM repair: {}", error_description),
            }],
            repair_time_us: start.elapsed().as_micros() as u64,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_json_repair_missing_brace() {
        let repairer = ToolCallRepair::new();
        let result = repairer.repair("read_file", r#"{"path": "/tmp/test.txt""#).await;
        assert!(result.valid, "Should auto-add missing brace: {:?}", result.round_results);
        assert_eq!(result.parameters["path"], "/tmp/test.txt");
    }

    #[tokio::test]
    async fn test_empty_params() {
        let repairer = ToolCallRepair::new();
        let result = repairer.repair("list_tools", "").await;
        assert!(result.valid, "Empty params should become {{}}");
    }

    #[tokio::test]
    async fn test_duplicate_detection() {
        let repairer = ToolCallRepair::new();
        let params = r#"{"path": "/tmp/x"}"#;
        let r1 = repairer.repair("read_file", params).await;
        assert!(r1.valid);
        repairer.mark_executed("read_file", &r1.parameters).await;

        let r2 = repairer.repair("read_file", params).await;
        assert!(!r2.valid, "Duplicate should be rejected");
        assert!(r2.round_results[2].message.contains("Duplicate"));
    }

    #[tokio::test]
    async fn test_truncation_repair() {
        let repairer = ToolCallRepair::new();
        let result = repairer.repair("write_file", r#"{"path": "/tmp/x", "content": "abc..."}"#).await;
        assert!(result.valid, "Truncated field should be removed");
        // After repair, the truncated "content" field should be removed
        let obj = result.parameters.as_object().unwrap();
        assert!(!obj.contains_key("content"), "Truncated content should be stripped");
        assert!(obj.contains_key("path"), "Valid path should remain");
    }
}
