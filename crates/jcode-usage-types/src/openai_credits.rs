/// A credit pool reported by ChatGPT, not a per-request receipt, API dollars,
/// or a banked rate-limit reset. OpenAI sometimes reports availability alone.
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct OpenAiCredits {
    pub workspace: bool,
    pub balance: Option<f64>,
    pub has_credits: Option<bool>,
    pub unlimited: Option<bool>,
    pub overage_limit_reached: Option<bool>,
    pub spend_limit_reached: Option<bool>,
    /// UTC timestamp of the successful usage read, unchanged on cache hits.
    pub observed_at: String,
}

impl OpenAiCredits {
    pub fn label(&self) -> &'static str {
        if self.workspace {
            "Workspace credits"
        } else {
            "Codex credits"
        }
    }

    pub fn display_value(&self) -> String {
        let mut value = match (self.unlimited, self.balance, self.has_credits) {
            (Some(true), _, _) => "unlimited".to_string(),
            (_, Some(n), _) if n > 0.0 && n < 0.01 => "<0.01 remaining".to_string(),
            (_, Some(n), _) => {
                let mut amount = format!("{n:.2}");
                let digits = amount.len() - 3;
                for i in (1..digits).rev().skip(2).step_by(3) {
                    amount.insert(i, ',');
                }
                format!("{amount} remaining")
            }
            (_, None, Some(true)) => "available · balance not reported".to_string(),
            (_, None, Some(false)) => "none available".to_string(),
            (_, None, None) => "balance not reported".to_string(),
        };
        if self.spend_limit_reached == Some(true) || self.overage_limit_reached == Some(true) {
            value.push_str(" · spending limit reached");
        }
        value
    }
}
