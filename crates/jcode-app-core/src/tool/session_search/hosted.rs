//! Hosted tools never call the local scanner, including on an empty or damaged
//! store. Only the query parser, scoring and rendering are shared.
use super::*;
use crate::tool::Registry;
use jcode_serverless::TenantContext;
use jcode_serverless::gateway::SearchTranscript;
use std::sync::Arc;

impl Registry {
    pub(crate) async fn bind_hosted_session_search(
        &self,
        ctx: &TenantContext,
        session: &str,
    ) -> Result<()> {
        if self.turn_allows("session_search") && ctx.mobile_workspace(session).is_none() {
            let search = HostedSessionSearch::bind(ctx, session)?;
            self.register(
                "session_search".into(),
                Arc::new(SessionSearchTool::Hosted(search)),
            )
            .await;
        }
        Ok(())
    }
}

pub(super) fn restrict_schema(schema: &mut Value) {
    if let Some(props) = schema["properties"].as_object_mut() {
        props.retain(|name, _| {
            matches!(
                name.as_str(),
                "intent"
                    | "query"
                    | "limit"
                    | "max_per_session"
                    | "include_current"
                    | "role"
                    | "after"
                    | "before"
                    | "context_before"
                    | "context_after"
                    | "model"
                    | "max_scan_sessions"
                    | "exhaustive"
            )
        });
        props.insert(
            "exhaustive".into(),
            json!({
                "type": "boolean",
                "description": "Search beyond recent hosted sessions, subject to service limits."
            }),
        );
    }
}

pub(super) async fn execute(
    search: HostedSessionSearch,
    text: String,
    query: QueryProfile,
    mut options: SearchOptions,
) -> Result<ToolOutput> {
    // A schema is not an authorization boundary. Old clients and compound
    // calls can still send local flags. These never add sources or raw data.
    options.include_external = false;
    options.include_system = false;
    options.include_tools = false;
    // Keep the permit in the blocking job even if the submitting turn ends.
    // This limits concurrent buffers, never shares any scan or query data.
    static SCANS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let permit = SCANS.acquire().await?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut report = SearchReport::default();
        report.truncated = search.scan(
            &options.current_session_id,
            options.include_current,
            options.max_scan_sessions,
            |record| {
                report.scanned_jcode_sessions += 1;
                let session = scoring_view(record);
                let before = report.results.len();
                append_session_results(&mut report.results, &session, |_| None, &query, &options);
                if report.results.len() > before {
                    report.candidate_jcode_sessions += 1;
                    // Keep the best hits so far, not every transcript in memory.
                    report.results.sort_unstable_by(compare_results);
                    report.results =
                        group_and_limit_results(std::mem::take(&mut report.results), &options);
                }
            },
        )?;
        let output = if report.results.is_empty() {
            let note = if report.truncated {
                " Scan truncated."
            } else {
                ""
            };
            format!(
                "No results found for '{}' in completed hosted sessions.{note}",
                text.trim()
            )
        } else {
            format_results(&text, &report, &options)
        };
        Ok(
            ToolOutput::new(crate::message::redact_preview_secrets(&output))
                .with_title("session_search"),
        )
    })
    .await?
}

/// An in-memory view, never Session::load(id) or a lookup of host-local todos.
fn scoring_view(record: SearchTranscript) -> Session {
    let mut session = Session::create_with_id(record.id, None, None);
    session.use_external_store(); // Discard the process working directory.
    session.is_debug = false;
    session.model = record.model;
    session.updated_at = record.modified.into();
    session.created_at = session.updated_at;
    session.messages = record
        .messages
        .into_iter()
        .enumerate()
        .map(|(i, (role, text))| StoredMessage {
            id: format!("gateway-{i}"),
            role,
            content: vec![ContentBlock::Text {
                text,
                cache_control: None,
            }]
            .into(),
            timestamp: None,
            tool_duration_ms: None,
            display_role: None,
            token_usage: None,
        })
        .collect();
    session
}
