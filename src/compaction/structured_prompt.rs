//! 结构化压缩 Prompt — 对标 Claude Code compact/prompt.ts 的 9 章节模板
//!
//! 双块输出：<analysis> → LLM 先草稿梳理 → <summary> → 最终摘要
//! 双重工具禁止：prompt 开头 + 末尾双重声明 "DO NOT call any tools"

/// 生成结构化压缩 Prompt（对标 Claude Code BASE_COMPACT_PROMPT）
pub fn structured_compaction_prompt(
    messages_text: &str,
    existing_summary: Option<&str>,
    intent_context: &str,
) -> String {
    let existing = existing_summary
        .map(|s| format!("\n## Previous Summary\n{}\n", s))
        .unwrap_or_default();

    format!(
        r#"DO NOT use any tools. This is a summarization task only.

Analyze the following conversation and produce a structured summary.
Output in two blocks: <analysis> then <summary>.

{existing}

## User Intent Context
{intent_context}

## Conversation to Summarize
{messages_text}

## Summary Format

<analysis>
(Your reasoning — what happened, what matters, what should be preserved. This block will be stripped before injection.)
</analysis>

<summary>
## 1. Primary Request and Intent
(Restate the user's original goal and intent in their own words)

## 2. Key Technical Concepts
(List important technical decisions, frameworks, APIs, architectures)

## 3. Files and Code Sections
(List every file that was read, modified, or created, with brief descriptions)

## 4. Errors and Fixes
(Every error encountered and how it was resolved — include user feedback)

## 5. Problem Solving
(How problems were approached — include failed attempts to avoid repetition)

## 6. All User Messages
(Preserve exact user messages — these MUST NOT be paraphrased or lost)

## 7. Pending Tasks
(What was requested but not yet completed)

## 8. Current Work
(What is being worked on right now — the most detailed section)

## 9. Optional Next Step
(One sentence suggestion with conversation quote)
</summary>

DO NOT call any tools. Output ONLY the analysis and summary blocks."#,
    )
}

/// 从 LLM 输出中剥离 <analysis> 块，只保留 <summary>
pub fn format_compacted_summary(raw: &str) -> String {
    if let Some(summary_start) = raw.find("<summary>") {
        let after = &raw[summary_start..];
        if let Some(summary_end) = after.find("</summary>") {
            return after[..summary_end + 10].to_string();
        }
        return after.to_string();
    }
    // 回退：无标记时，去掉 <analysis> 部分
    if let Some(analysis_end) = raw.find("</analysis>") {
        return raw[analysis_end + 12..].trim().to_string();
    }
    raw.to_string()
}

/// 按 API 往返轮次分组消息（对标 Claude Code groupMessagesByApiRound）
/// 确保压缩时不切断 tool_use/tool_result 配对
pub fn group_by_turn<'a>(messages: &'a [(&'a str, &'a str)]) -> Vec<Vec<usize>> {
    let mut groups = Vec::new();
    let mut current = Vec::new();
    let mut last_role: Option<&str> = None;

    for (i, (role, _content)) in messages.iter().enumerate() {
        // assistant → user 转换 = 新轮次
        if *role == "user" && last_role == Some("assistant") && !current.is_empty() {
            groups.push(std::mem::take(&mut current));
        }
        current.push(i);
        last_role = Some(role);
    }
    if !current.is_empty() {
        groups.push(current);
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_structured_prompt_contains_chapters() {
        let prompt = structured_compaction_prompt("hello", None, "fix bug");
        assert!(prompt.contains("DO NOT use any tools"));
        assert!(prompt.contains("Primary Request and Intent"));
        assert!(prompt.contains("Files and Code Sections"));
        assert!(prompt.contains("Errors and Fixes"));
        assert!(prompt.contains("All User Messages"));
        assert!(prompt.contains("Current Work"));
    }

    #[test]
    fn test_format_compacted_summary_strips_analysis() {
        let raw = "<analysis>\nSome reasoning\n</analysis>\n<summary>\n## 1. Goal\nFix the bug\n</summary>";
        let formatted = format_compacted_summary(raw);
        assert!(!formatted.contains("Some reasoning"));
        assert!(formatted.contains("Fix the bug"));
    }

    #[test]
    fn test_group_by_turn() {
        let msgs: Vec<(&str, &str)> = vec![
            ("user", "hello"),
            ("assistant", "hi"),
            ("user", "fix"),
            ("assistant", "ok"),
            ("user", "thanks"),
        ];
        let groups = group_by_turn(&msgs);
        assert_eq!(groups.len(), 3); // 3 turns
    }
}
