//! A verified turn can add the managed slot alongside ordinary device workers.
//! Persist only the selection, never a credential, connection, or launch request.
use super::*;
use crate::tool::env::EnvTool;
use jcode_serverless::TenantStore;

struct Selection {
    store: TenantStore,
    path: PathBuf,
}

impl Selection {
    fn selected(&self) -> Result<bool> {
        match self.store.read_optional(&self.path)?.as_deref() {
            None | Some(b"device") => Ok(false),
            Some(b"sandbox") => Ok(true),
            Some(_) => bail!("Unknown workspace selection. No tool was run."),
        }
    }

    fn save(&self, selected: bool) -> Result<()> {
        self.store
            .replace_scoped(&self.path, if selected { b"sandbox" } else { b"device" })
            .context("Could not save workspace selection")
    }
}

impl Pool {
    /// Called before the agent runs. No SSH, account lease, or guest is created.
    /// The caller holds the returned permit only through this turn's execution.
    pub(in crate::serverless_runtime) async fn install(
        self: &Arc<Self>,
        registry: &Registry,
        ctx: &TenantContext,
        id: &str,
    ) -> Result<Option<worker::Turn>> {
        let session = ctx.execution_scope(id);
        let workspace = ctx.sandbox_workspace(id).cloned();
        let (selection, permit) = if ctx.mobile_workspace(id).is_some() {
            for name in registry.tool_names().await {
                if !worker::allowed(&name) {
                    registry.unregister(&name).await;
                }
            }
            (None, None)
        } else {
            let selection = Selection {
                store: ctx.store().clone(),
                path: PathBuf::from("workspace-selection").join(id),
            };
            let selected = selection.selected()?;
            if workspace.is_none() && !selected && !worker::selected(&session) {
                return Ok(None);
            }
            let permit = worker::enter(&session, selected, workspace.is_some());
            (Some(selection), Some(permit))
        };
        registry
            .register(
                "env".into(),
                Arc::new(CloudEnv {
                    pool: self.clone(),
                    workspace,
                    session,
                    selection,
                    change: Default::default(),
                }),
            )
            .await;
        Ok(permit)
    }
}

struct CloudEnv {
    pool: Arc<Pool>,
    workspace: Option<MobileWorkspace>,
    session: String,
    // Only ordinary sessions can select devices. A client without a fresh
    // capability may switch back to a device, never inherit a guest.
    selection: Option<Selection>,
    change: tokio::sync::Mutex<()>,
}

impl CloudEnv {
    fn status(&self) -> ToolOutput {
        let slot = remote_exec::list_envs(&self.session)
            .into_iter()
            .find(|e| e.name == worker::NAME && e.online);
        match slot {
            Some(slot) if slot.active => ToolOutput::new(format!(
                "Sandbox online (active). Workspace tools run there, cwd {}. Device files are not copied. Idle connections close automatically.",
                self.workspace
                    .as_ref()
                    .map_or("/home/jcode", MobileWorkspace::directory)
            )),
            Some(_) => ToolOutput::new(
                "Sandbox online (not selected). Use env action=sandbox to select it.",
            ),
            None if self.selection.is_some() && worker::selected(&self.session) => ToolOutput::new(
                "Sandbox selected but offline. Use env action=sandbox to reconnect or action=switch with a connected device. No sandbox was started.",
            ),
            None => ToolOutput::new("Sandbox not attached to this chat. No sandbox was started."),
        }
    }

    async fn sandbox(&self, input: &Value) -> Result<ToolOutput> {
        let workspace = self.workspace.as_ref().context(
            "No sandbox authority for this turn. Reconnect or switch to a connected device.",
        )?;
        ensure!(
            input
                .as_object()
                .is_some_and(|o| o.iter().all(|(k, v)| match k.as_str() {
                    "action" | "intent" | "operation" => true,
                    "name" => v.is_null() || v == worker::NAME,
                    "timeout_seconds" => v.is_null(),
                    _ => false,
                })),
            "Only the managed account sandbox can be selected. No changes made."
        );
        let operation = match input.get("operation") {
            None | Some(Value::Null) => "connect",
            Some(value) => value.as_str().context("Invalid sandbox operation")?,
        };
        if operation == "status" {
            return Ok(self.status());
        }
        let _change = self.change.lock().await;
        ensure!(
            workspace.is_live(),
            "Sandbox authorization expired. Start a new turn."
        );
        match operation {
            "connect" => {
                // Pin the user's isolation choice before the first await. A
                // failed or cancelled admission must not leave the next tool
                // pointed at the laptop, even after a gateway restart.
                if let Some(selection) = &self.selection
                    && !worker::selected(&self.session)
                {
                    selection.save(true)?;
                    worker::select(&self.session);
                }
                timeout(START_LIMIT, self.pool.start(workspace))
                    .await
                    .context(
                        "Sandbox connection timed out. Check env action=list before retrying.",
                    )??;
                ensure!(
                    workspace.is_live(),
                    "Sandbox authorization expired. Start a new turn."
                );
                Ok(self.status())
            }
            "release" => {
                if worker::release(&self.session)? {
                    Ok(ToolOutput::new(
                        "Released this chat's sandbox connection. Other chats are unaffected. No device was selected automatically.",
                    ))
                } else {
                    Ok(ToolOutput::new(
                        "No sandbox connection to release in this chat.",
                    ))
                }
            }
            _ => bail!("Use sandbox operation connect, status, or release. No changes made."),
        }
    }
}

#[async_trait]
impl Tool for CloudEnv {
    fn name(&self) -> &str {
        "env"
    }

    fn description(&self) -> &str {
        if self.workspace.is_none() {
            return "List, switch or wait for connected environments. Sandbox access needs a signed-in, supported client. Select a connected device explicitly to leave the sandbox.";
        }
        if self.selection.is_none() {
            return "Serverless chat needs no sandbox. action=list checks this chat without starting anything. Only when workspace access is needed, use action=sandbox alone to connect or reuse the account sandbox before running workspace tools. Idle connections close automatically.";
        }
        "List, switch or wait for execution devices. Serverless chat needs no workspace. Use action=list to check. Keep the current selection. Use a connected device unless isolation is requested. Do not switch back automatically. If workspace access is needed and no suitable device is available, call action=sandbox alone to connect or reuse the managed sandbox. No checkout is copied. Use action=switch with a device name to switch back."
    }

    fn parameters_schema(&self) -> Value {
        let mut schema = EnvTool::new().parameters_schema();
        if self.workspace.is_none() {
            return schema;
        }
        if self.selection.is_none() {
            schema["properties"] = json!({"action":{"type":"string","enum":["list","sandbox"]},
                "intent":crate::tool::intent_schema_property()});
        } else {
            schema["properties"]["action"]["enum"] = json!(["list", "switch", "wait", "sandbox"]);
        }
        schema["additionalProperties"] = false.into();
        schema["properties"]["operation"] = json!({"type":"string", "enum":["connect","status","release"],
            "description":"Only for action=sandbox. Default connect selects a new or existing workspace. Status never starts compute. Release disconnects only this chat when idle."});
        schema
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        ensure!(self.session == ctx.session_id, "Cloud session changed");
        let action = input["action"].as_str().unwrap_or_default();
        if action == "sandbox" {
            return self.sandbox(&input).await;
        }
        ensure!(
            input["operation"].is_null(),
            "operation requires action=sandbox"
        );
        let Some(selection) = &self.selection else {
            ensure!(action == "list", "Use env action=list or action=sandbox.");
            return if remote_exec::list_envs(&self.session)
                .iter()
                .any(|e| e.online)
            {
                Ok(self.status())
            } else {
                Ok(ToolOutput::new(worker::NO_ENV))
            };
        };
        if action == "switch" {
            let _change = self.change.lock().await;
            let was_sandbox = worker::selected(&self.session);
            let result = EnvTool::new().execute(input, ctx).await?;
            if was_sandbox && let Err(error) = selection.save(false) {
                worker::select(&self.session);
                return Err(error);
            }
            return Ok(result);
        }
        if self.workspace.is_some() {
            ensure!(
                matches!(action, "list" | "wait"),
                "Use env action=list, switch, wait, or sandbox."
            );
        }
        if action == "list"
            && self.workspace.is_some()
            && remote_exec::list_envs(&self.session).is_empty()
        {
            return Ok(ToolOutput::new(worker::NO_ENV));
        }
        EnvTool::new().execute(input, ctx).await
    }
}
