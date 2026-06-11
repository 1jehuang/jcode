//! True Summary — 真实摘要生成器，替代模板占位
//!
//! 提供两条摘要路径：
//!   1. LLM 摘要（主路径）— 调用 InferenceRouter 生成对话摘要
//!   2. TF-IDF 句子挑选（回退路径）— 不需要 LLM
//!
//! 对标 Claude Code 的 compactConversation() summary 生成

use serde::{Deserialize, Serialize};

/// 摘要策略
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SummaryStrategy {
    /// LLM 生成摘要（高质量）
    Llm,
    /// TF-IDF top-k 句子挑选（轻量，不需要 LLM）
    TfIdfTopK { k: usize },
}

/// 真实摘要结果
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrueSummary {
    /// 摘要文本
    pub text: String,
    /// 使用的策略
    pub strategy: SummaryStrategy,
    /// 是否保留了用户原始意图
    pub intent_preserved: bool,
}

/// 真实摘要生成器
pub struct TrueSummarizer;

impl TrueSummarizer {
    /// TF-IDF top-k 句子挑选（对标 Claude Code 的重叠保留策略）
    ///
    /// 算法：
    ///   1. 对所有句子做 TF-IDF 向量化
    ///   2. 计算每个句子与目标 query 的余弦相似度
    ///   3. 取 top-k 个句子按原始顺序排列
    pub fn tfidf_summarize(
        sentences: &[&str],
        query_keywords: &[&str],
        k: usize,
    ) -> TrueSummary {
        if sentences.is_empty() {
            return TrueSummary {
                text: String::new(),
                strategy: SummaryStrategy::TfIdfTopK { k },
                intent_preserved: false,
            };
        }

        let k = k.min(sentences.len());

        // 构建 TF 字典
        let mut doc_tf: Vec<std::collections::HashMap<String, f64>> = Vec::new();
        let mut df: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let n = sentences.len();

        for s in sentences {
            let tokens = crate::intent_archive::zh_tokenizer::tokenize(s);
            let mut tf = std::collections::HashMap::<String, f64>::new();
            for t in &tokens {
                *tf.entry(t.clone()).or_insert(0.0) += 1.0;
            }
            // 归一化
            let total = tokens.len() as f64;
            for v in tf.values_mut() {
                *v /= total;
            }
            // 更新 DF
            for t in tf.keys() {
                *df.entry(t.clone()).or_insert(0) += 1;
            }
            doc_tf.push(tf);
        }

        // 构建 query vector
        let mut query_tf = std::collections::HashMap::<String, f64>::new();
        for &kw in query_keywords {
            for token in crate::intent_archive::zh_tokenizer::tokenize(kw) {
                *query_tf.entry(token).or_insert(0.0) += 1.0;
            }
        }
        let q_total = query_tf.len() as f64;
        for v in query_tf.values_mut() {
            *v /= q_total;
        }

        // 评分每个句子
        let mut scored: Vec<(usize, f64)> = (0..n)
            .map(|i| {
                let tf = &doc_tf[i];
                let score: f64 = query_tf.iter()
                    .map(|(t, qv)| {
                        let tv = tf.get(t).copied().unwrap_or(0.0);
                        let df_t = *df.get(t).unwrap_or(&1) as f64;
                        let idf = ((n as f64 + 1.0) / (df_t + 1.0)).ln() + 1.0;
                        qv * tv * idf
                    })
                    .sum();
                (i, score)
            })
            .collect();

        // 按得分排序取 top-k
        scored.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));

        let mut selected_indices: Vec<usize> = scored.iter().take(k).map(|(i, _)| *i).collect();
        // 按原始顺序排列
        selected_indices.sort();

        let text = selected_indices.iter()
            .map(|&i| sentences[i])
            .collect::<Vec<_>>()
            .join("\n");

        TrueSummary {
            text,
            strategy: SummaryStrategy::TfIdfTopK { k },
            intent_preserved: true,
        }
    }

    /// LLM 摘要（通过 InferenceRouter）
    pub async fn llm_summarize(
        router: &crate::rest_llm::InferenceRouter,
        conversation: &str,
        intent_context: &str,
    ) -> TrueSummary {
        let prompt = format!(
            r#"Summarize the following conversation. 
            Output format:
            ## What was discussed
            (2-3 sentences)

            ## Key decisions made
            (bullet points)

            ## Remaining work
            (1 sentence)

            User intent context: {}

            Conversation:
            {}"#,
            intent_context, conversation
        );

        match router.chat_completion(
            &prompt,
            "You are a precise conversation summarizer. Retain all user requirements verbatim. Output concise structured summary.",
        ).await {
            Ok(summary) => TrueSummary {
                text: summary,
                strategy: SummaryStrategy::Llm,
                intent_preserved: true,
            },
            Err(_) => {
                // LLM 失败 → 回退到 TF-IDF
                let sentences: Vec<&str> = conversation.lines().collect();
                let keywords: Vec<&str> = intent_context.split_whitespace().collect();
                let mut s = Self::tfidf_summarize(&sentences, &keywords, 5);
                s.strategy = SummaryStrategy::TfIdfTopK { k: 5 };
                s
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tfidf_summarize_zh() {
        let sentences = vec![
            "帮我修复 Cargo.toml 的编译错误",
            "这个 bug 是昨天引入的",
            "我已经检查了依赖版本",
            "还需要更新 build.rs",
            "总共 3 个错误需要修",
        ];
        let keywords = vec!["Cargo.toml", "编译错误", "修复"];
        let summary = TrueSummarizer::tfidf_summarize(&sentences, &keywords, 3);
        assert!(summary.text.contains("Cargo.toml"));
        assert!(summary.intent_preserved);
    }

    #[test]
    fn test_tfidf_summarize_en() {
        let sentences = vec![
            "The compilation error is in delivery_pipeline.rs",
            "We need to add more test coverage",
            "The architecture diagram should include Mermaid",
            "Previous fix was incomplete",
            "Let's refactor the DesignRing",
        ];
        let keywords = vec!["compilation", "error", "delivery_pipeline"];
        let summary = TrueSummarizer::tfidf_summarize(&sentences, &keywords, 2);
        assert!(!summary.text.is_empty());
    }

    #[test]
    fn test_tfidf_empty() {
        let summary = TrueSummarizer::tfidf_summarize(&[], &[], 3);
        assert!(summary.text.is_empty());
    }
}
