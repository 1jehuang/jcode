//! Purpose: Create, list and cancel durable scheduled tasks.
//! Invariants: Cancellation checks creator ownership and listing includes owned terminal and uncertain receipts.
//! Outbound module/file tree:
//! crates/jcode-app-core/src/tool/ambient/schedule.rs
//! ├── crates/jcode-app-core/src/ambient.rs
//! ├── crates/jcode-app-core/src/tool/ambient.rs
//! ├── crates/jcode-app-core/src/tool/mod.rs
//! ├── crates/jcode-app-core/src/tool/serde_coerce.rs
//! ├── external: anyhow [runtime]
//! ├── external: async_trait [runtime]
//! ├── external: chrono [runtime]
//! ├── external: serde [runtime]
//! ├── external: serde_json [runtime]
//! └── external: std [runtime]
//! Inbound consuming file tree:
//! crates/jcode-app-core/src/tool/ambient/schedule.rs
//! └── crates/jcode-app-core/src/tool/ambient.rs
use super::*;

pub struct ScheduleTool;
impl Default for ScheduleTool {
    fn default() -> Self {
        Self::new()
    }
}
impl ScheduleTool {
    pub fn new() -> Self {
        Self
    }
}

#[derive(Deserialize)]
pub(super) struct ScheduleToolInput {
    #[serde(default)]
    pub(super) action: Option<String>,
    #[serde(default)]
    pub(super) schedule_id: Option<String>,
    #[serde(default)]
    pub(super) task: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::tool::serde_coerce::opt_u32_from_string_or_number"
    )]
    pub(super) wake_in_minutes: Option<u32>,
    #[serde(default)]
    pub(super) wake_at: Option<String>,
    #[serde(default)]
    pub(super) priority: Option<String>,
    #[serde(default)]
    pub(super) relevant_files: Vec<String>,
    #[serde(default)]
    pub(super) background_context: Option<String>,
    #[serde(default)]
    pub(super) success_criteria: Option<String>,
    #[serde(default)]
    pub(super) target: Option<String>,
}

#[async_trait]
impl Tool for ScheduleTool {
    fn name(&self) -> &str {
        "schedule"
    }
    fn description(&self) -> &str {
        "Schedule independent future tasks."
    }
    fn parameters_schema(&self) -> Value {
        json!({"type":"object", "properties": {
            "intent": crate::tool::intent_schema_property(),
            "action": {"type":"string", "enum":["create","list","cancel"], "description":"Action. Defaults to create."},
            "schedule_id": {"type":"string", "description":"Scheduled task ID. Required to cancel."},
            "task": {"type":"string", "description":"Independent future task. Required to create."},
            "wake_in_minutes": {"type":"integer", "description":"Minutes until wake."},
            "wake_at": {"type":"string", "description":"ISO 8601 wake timestamp."},
            "priority": {"type":"string", "enum":["low","normal","high"]},
            "relevant_files": {"type":"array", "items":{"type":"string"}},
            "background_context": {"type":"string"},
            "success_criteria": {"type":"string"},
            "target": {"type":"string", "enum":["resume","spawn","ambient"], "description":"Default resume returns to the originating session."}
        }})
    }
    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        let params: ScheduleToolInput = serde_json::from_value(input)?;
        match params.action.as_deref().unwrap_or("create") {
            "create" => self.execute_create(params, ctx).await,
            "list" => self.execute_list(&ctx.session_id).await,
            "cancel" => self.execute_cancel(params, &ctx.session_id).await,
            other => anyhow::bail!(
                "Invalid action '{}'. Expected one of: create, list, cancel",
                other
            ),
        }
    }
}

impl ScheduleTool {
    async fn execute_create(
        &self,
        params: ScheduleToolInput,
        ctx: ToolContext,
    ) -> Result<ToolOutput> {
        let task = params
            .task
            .clone()
            .ok_or_else(|| anyhow::anyhow!("task is required for action=create"))?;
        anyhow::ensure!(
            params.wake_in_minutes.is_some() || params.wake_at.is_some(),
            "Either wake_in_minutes or wake_at is required. This tool is for scheduling future tasks."
        );
        let wake_at = params
            .wake_at
            .as_ref()
            .map(|ts| {
                ts.parse::<chrono::DateTime<Utc>>()
                    .map_err(|e| anyhow::anyhow!("Invalid wake_at timestamp: {}", e))
            })
            .transpose()?;
        let working_dir = ctx.working_dir.as_ref().map(|p| p.display().to_string());
        let git_branch = ctx
            .working_dir
            .as_ref()
            .and_then(|wd| {
                std::process::Command::new("git")
                    .args(["rev-parse", "--abbrev-ref", "HEAD"])
                    .current_dir(wd)
                    .output()
                    .ok()
            })
            .and_then(|out| {
                if out.status.success() {
                    String::from_utf8(out.stdout)
                        .ok()
                        .map(|s| s.trim().to_string())
                } else {
                    None
                }
            });
        let target = parse_schedule_target(params.target.as_deref(), &ctx.session_id)?;
        let target_summary = format_schedule_target(&target);
        let request = ScheduleRequest {
            wake_in_minutes: params.wake_in_minutes,
            wake_at,
            context: task.clone(),
            priority: parse_priority(params.priority.as_deref()),
            target,
            created_by_session: ctx.session_id.clone(),
            working_dir: working_dir.clone(),
            task_description: Some(task.clone()),
            relevant_files: params.relevant_files.clone(),
            git_branch,
            additional_context: {
                let mut parts = Vec::new();
                if let Some(ref bg) = params.background_context {
                    parts.push(format!("Background: {}", bg));
                }
                if let Some(ref sc) = params.success_criteria {
                    parts.push(format!("Success criteria: {}", sc));
                }
                parts.push(format!("Scheduled by session: {}", ctx.session_id));
                Some(parts.join("\n"))
            },
        };
        let mut manager = AmbientManager::new()?;
        let id = manager.schedule(request)?;
        nudge_schedule_runner();
        let when = params.wake_at.clone().unwrap_or_else(|| {
            params
                .wake_in_minutes
                .map(|mins| format!("in {}", crate::ambient::format_minutes_human(mins)))
                .unwrap_or_else(|| "unspecified".into())
        });
        let mut summary = format!("Scheduled task '{}' for {} (id: {})", task, when, id);
        if let Some(ref wd) = working_dir {
            summary.push_str(&format!("\nWorking directory: {}", wd));
        }
        if !params.relevant_files.is_empty() {
            summary.push_str(&format!(
                "\nRelevant files: {}",
                params.relevant_files.join(", ")
            ));
        }
        summary.push_str(&format!("\nTarget: {}", target_summary));
        Ok(ToolOutput::new(summary).with_title(format!("scheduled: {}", task)))
    }

    async fn execute_list(&self, owner: &str) -> Result<ToolOutput> {
        let mut manager = AmbientManager::new()?;
        let mut items = manager.queue_mut().delivery_states()?;
        items.retain(|(item, _)| item.created_by_session == owner);
        items.sort_by_key(|(item, _)| item.scheduled_for);
        if items.is_empty() {
            return Ok(ToolOutput::new("No scheduled tasks."));
        }
        let mut summary = format!("{} scheduled task(s):", items.len());
        for (item, state) in items {
            summary.push_str(&format!("\n{} | {:?}", format_scheduled_item(&item), state));
        }
        Ok(ToolOutput::new(summary).with_title("scheduled tasks"))
    }

    async fn execute_cancel(&self, params: ScheduleToolInput, owner: &str) -> Result<ToolOutput> {
        let id = params
            .schedule_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("schedule_id is required for action=cancel"))?;
        let mut manager = AmbientManager::new()?;
        let Some(item) = manager.queue_mut().cancel_owned(id, Some(owner))? else {
            anyhow::bail!("No scheduled task found with id '{}'", id);
        };
        nudge_schedule_runner();
        Ok(ToolOutput::new(format!(
            "Cancelled scheduled task '{}' for {} (id: {})",
            item.task_description.as_deref().unwrap_or(&item.context),
            item.scheduled_for,
            item.id
        ))
        .with_title(format!("cancelled: {}", item.id)))
    }
}
