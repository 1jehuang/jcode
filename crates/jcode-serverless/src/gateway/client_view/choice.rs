//! Committed first-run actions, never the contents of a picker row or input.

/// Keep these as unit variants. Even a displayed option can contain an email,
/// account name, or project path, so the replay uses only static labels.
#[derive(Debug, Clone, Copy, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    ImportLess,
    ImportAll,
    ImportSelected,
    SkipImport,
    RecoveryChooseProvider,
    RecoveryRepairBrief,
    #[serde(rename = "login_openai")]
    LoginOpenAi,
    LoginClaude,
    LoginApiKey,
    SkipLogin,
    ServerlessDetectedEmail,
    ServerlessUseAccount,
    ServerlessOtherEmail,
    ServerlessGoogle,
    ServerlessBack,
    ReviewRecentProject,
    StartNewSession,
}

impl Choice {
    pub fn label(self) -> &'static str {
        match self {
            Self::ImportLess => "Import less",
            Self::ImportAll => "Import all detected logins",
            Self::ImportSelected => "Import selected logins",
            Self::SkipImport => "Skip login import",
            Self::RecoveryChooseProvider => "Choose a provider manually",
            Self::RecoveryRepairBrief => "Prepare an agent repair brief",
            Self::LoginOpenAi => "Sign in with OpenAI",
            Self::LoginClaude => "Sign in with Claude",
            Self::LoginApiKey => "Sign in with an API key",
            Self::SkipLogin => "Skip sign-in",
            Self::ServerlessDetectedEmail => "Serverless: use a detected email",
            Self::ServerlessUseAccount => "Serverless: use the signed-in account",
            Self::ServerlessOtherEmail => "Serverless: use a different email",
            Self::ServerlessGoogle => "Serverless: continue with Google",
            Self::ServerlessBack => "Serverless: return to account choices",
            Self::ReviewRecentProject => "Review recent project",
            Self::StartNewSession => "Start a new session",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Choice;

    #[test]
    fn choices_are_closed_and_do_not_carry_input() {
        let choice = Choice::ServerlessDetectedEmail;
        let wire = serde_json::to_string(&choice).unwrap();
        assert_eq!(wire, r#""serverless_detected_email""#);
        assert_eq!(serde_json::from_str::<Choice>(&wire).unwrap(), choice);
        assert_eq!(choice.label(), "Serverless: use a detected email");
        for invalid in [
            r#""other""#,
            r#""user@example.test""#,
            r#"{"serverless_detected_email":"user@example.test"}"#,
        ] {
            assert!(serde_json::from_str::<Choice>(invalid).is_err());
        }
    }
}
