//! A verified turn can add the managed slot alongside ordinary device workers.
//! Persist only the selection, never a credential, connection, or launch request.
use super::*;
use crate::tool::env::EnvTool;
use crate::tool::remote_exec::mobile_device::{self, OWNER_PREFIX};
use jcode_serverless::TenantStore;

const CONTINUATION: &str = "This phone continuation has no device access. Use env action=sandbox only for self-contained work needing an isolated workspace. Device files and changes are not copied. If the task needs the original laptop or its state, wait to resume there.";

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
        let (selection, permit) = if let Some(mobile) = ctx.mobile_workspace(id) {
            for name in registry.tool_names().await {
                if !worker::allowed(&name) {
                    registry.unregister(&name).await;
                }
            }
            (
                None,
                Some(worker::enter_workspace(
                    mobile,
                    &self.devices,
                    false,
                    registry.turn_allows("env"),
                )),
            )
        } else {
            let selection = Selection {
                store: ctx.store().clone(),
                path: PathBuf::from("workspace-selection").join(id),
            };
            let selected = selection.selected()?;
            if workspace.is_none() && !selected && !worker::selected(&session) {
                return Ok(None);
            }
            let allowed = registry.turn_allows("env");
            let permit = match &workspace {
                Some(verified) => {
                    worker::enter_workspace(verified, &self.devices, selected, allowed)
                }
                None => worker::enter(&session, selected, false, allowed),
            };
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
    // Only native sessions persist a choice. Cloud laptop access requires an
    // explicit switch on a fresh authenticated turn and never survives it.
    selection: Option<Selection>,
    change: tokio::sync::Mutex<()>,
}

impl CloudEnv {
    fn sandbox_only(&self) -> bool {
        // A phone continuation never inherits a session worker or a mobile
        // share. Only explicit, account-bound laptop enrollment can add one.
        self.selection.is_none()
            && self
                .workspace
                .as_ref()
                .is_some_and(|w| w.mobile_id().is_none() && !self.pool.devices.has_owner(w))
    }

    fn status(&self) -> ToolOutput {
        let slot = remote_exec::list_envs(&self.session)
            .into_iter()
            .find(|e| e.name == worker::NAME && e.online);
        match slot {
            Some(slot) if slot.active => ToolOutput::new(format!(
                "Sandbox online (active). Workspace tools run there, cwd {}. Device files are not copied. Idle connections close automatically.{}",
                self.workspace
                    .as_ref()
                    .map_or("/home/jcode", MobileWorkspace::directory),
                if self
                    .workspace
                    .as_ref()
                    .is_some_and(MobileWorkspace::github_enabled)
                {
                    " GitHub is linked for this turn. Use normal git with https://github.com/OWNER/REPO.git for allowed repos. Only push when authorized. Never ask for, inspect or print credentials."
                } else if self.selection.is_none() {
                    " No mobile GitHub connection for this turn. If private access or a push is needed, the user can connect in Mobile Settings > GitHub and send a new message. Never request a token in chat."
                } else {
                    ""
                }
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

    async fn shared(&self, action: Option<&str>, input: &Value) -> Result<ToolOutput> {
        let workspace = self
            .workspace
            .as_ref()
            .context("No Cloud authorization for this turn.")?;
        ensure!(
            workspace.device_authorized(),
            "Cloud authorization expired. Start a new turn."
        );
        ensure!(
            input
                .as_object()
                .is_some_and(
                    |fields| fields.iter().all(|(key, value)| match key.as_str() {
                        "action" | "intent" => true,
                        "name" => value.is_null() || action != Some("list"),
                        "timeout_seconds" =>
                            value.is_null() || action == Some("wait") && value.is_u64(),
                        "operation" => value.is_null(),
                        _ => false,
                    })
                ),
            "Unexpected Cloud environment arguments."
        );
        if action == Some("list") {
            let inventory = self.pool.devices.list(workspace);
            let devices = inventory.rows;
            if workspace.mobile_id().is_none() && devices.is_empty() {
                return Ok(ToolOutput::new(format!(
                    "{}\n{CONTINUATION}{}",
                    self.status().output,
                    inventory.warning
                )));
            }
            let sandbox = if remote_exec::list_envs(&self.session)
                .iter()
                .any(|e| e.online)
            {
                self.status().output
            } else if devices.is_empty() {
                worker::NO_ENV.to_owned()
            } else {
                "Sandbox not attached. Use action=sandbox for isolation.".to_owned()
            };
            let devices = if devices.is_empty() {
                let id = workspace.mobile_id().context(CONTINUATION)?;
                format!(
                    "No computers shared. To allow this chat full shell and file access as the local user, the owner can run `jcode server share --session {id}` on the laptop. Stop it there to revoke."
                )
            } else {
                format!("Shared computers (switch explicitly for this turn):{devices}")
            };
            return Ok(ToolOutput::new(format!(
                "{sandbox}\n{devices}{}",
                inventory.warning
            )));
        }
        let selector = input["name"].as_str().unwrap_or("");
        let name = if self.selection.is_some() {
            selector
                .strip_prefix(OWNER_PREFIX)
                .context("Use the exact owner device from env action=list.")?
        } else {
            selector
        };
        match action {
            Some("switch") => {
                // No shared device has an empty name. A malformed switch must
                // still go through select's live authorization and offline checks.
                let directory = self.pool.devices.select(workspace, name)?;
                Ok(ToolOutput::new(format!(
                    "Switched to {selector} for this turn. Workspace tools now run there as the local user, cwd {}. No files copied. Recheck paths before working.",
                    directory.display()
                )))
            }
            Some("wait") => {
                ensure!(
                    jcode_serverless::gateway::valid_device_name(name),
                    "Use a shared computer name from env action=list."
                );
                let seconds = input["timeout_seconds"].as_u64().unwrap_or(600);
                let ready = self.pool.devices.wait(workspace, name, seconds).await;
                Ok(ToolOutput::new(if ready {
                    format!(
                        "{selector} is online. Use env action=switch name={selector} to select it."
                    )
                } else {
                    format!("{selector} is unavailable. No changes made.")
                }))
            }
            _ => bail!("Use env action=list, status, switch, wait, or sandbox."),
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
            "Only the managed account sandbox can be selected. Check env action=list before continuing."
        );
        let operation = match input.get("operation") {
            None | Some(Value::Null) => "connect",
            Some(value) => value.as_str().context("Invalid sandbox operation")?,
        };
        if operation == "status" {
            return Ok(self.status());
        }
        ensure!(
            workspace.is_live(),
            "Sandbox authorization expired. Start a new turn."
        );
        match operation {
            "connect" => {
                // Pin the user's isolation choice before the first await. A
                // failed or cancelled admission must not leave the next tool
                // pointed at the laptop, even after a gateway restart.
                if let Some(selection) = &self.selection {
                    if !worker::selected(&self.session) {
                        selection.save(true)?;
                        worker::select(&self.session);
                    }
                } else {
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
                worker::record_visit(&self.session);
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
            _ => bail!(
                "Use sandbox operation connect, status, or release. Check env action=list before continuing."
            ),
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
            return "List, check status, switch or wait for connected environments. Sandbox access needs a signed-in, supported client. Select a connected device explicitly to leave the sandbox.";
        }
        if self.sandbox_only() {
            return CONTINUATION;
        }
        if self.selection.is_none() {
            return "Use action=list to check computers and sandbox. Owner-enrolled computers are preauthorized for work needing the user's laptop or local files, without another permission prompt. Use other shares only when requested. Use action=switch with the listed name for this turn (full local shell). action=wait requires a name and does not switch. Use action=sandbox for isolated work. No files are copied. Verify the result before issuing tools.";
        }
        "Use action=list to check devices. Keep the active workspace unless the task needs another. Owner-enrolled devices (owner:NAME) are preauthorized for local work without another permission prompt. Use action=switch with the exact listed name for this turn. action=wait does not select. Never substitute a machine for a requested device or sandbox. Use action=sandbox separately for isolation. Check the result before running tools. No files are copied."
    }

    fn parameters_schema(&self) -> Value {
        let mut schema = EnvTool::new().parameters_schema();
        if self.workspace.is_none() {
            return schema;
        }
        if self.sandbox_only() {
            // A continuation must not inherit any device-specific arguments.
            schema["properties"] = json!({
                "intent": schema["properties"]["intent"],
                "action": {
                    "type": "string",
                    "enum": ["list", "status", "sandbox"],
                    "description": "List or check status (link, CPU, RAM, disk) without starting compute, or manage the isolated sandbox."
                }
            });
        } else {
            schema["properties"]["action"]["enum"] =
                json!(["list", "status", "switch", "wait", "sandbox"]);
            if self.selection.is_none() {
                schema["properties"]["name"]["description"] = json!(
                    "Exact name from list. For status, omit for all visible environments. Required for switch and wait."
                );
            }
        }
        schema["additionalProperties"] = false.into();
        schema["properties"]["operation"] = json!({"type":"string", "enum":["connect","status","release"],
            "description":"Only for action=sandbox. Default connect selects a new or existing workspace. Status never starts compute. Release disconnects only this chat when idle."});
        schema
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolOutput> {
        ensure!(self.session == ctx.session_id, "Cloud session changed");
        let action = input["action"].as_str();
        let operation = input["operation"].as_str();
        let owner_request = self.selection.is_some()
            && matches!(action, Some("switch" | "wait"))
            && input["name"]
                .as_str()
                .is_some_and(|n| n.trim().starts_with(OWNER_PREFIX));
        // Serialize route changes *before* validating arguments. A malformed
        // switch or sandbox connect must not leave the prior Cloud route live.
        // Status, list and wait are read-only and never wait on a startup.
        let _change = match action {
            Some("switch") => Some(self.change.lock().await),
            Some("sandbox") if operation != Some("status") => Some(self.change.lock().await),
            _ => None,
        };
        if self.sandbox_only() {
            ensure!(
                matches!(action, Some("list" | "sandbox"))
                    || (action == Some("status") && input["name"].is_null()),
                CONTINUATION
            );
        } else if let Some(workspace) = &self.workspace
            && (action == Some("switch")
                || (action == Some("sandbox") && !matches!(operation, Some("status" | "release"))))
        {
            mobile_device::begin_selection(workspace, owner_request)?;
        }
        if action == Some("sandbox") {
            return self.sandbox(&input).await;
        }
        ensure!(
            input["operation"].is_null(),
            "operation requires action=sandbox"
        );
        if action == Some("status") {
            let cloud = self
                .workspace
                .as_ref()
                .map(|w| (self.pool.devices.as_ref(), w));
            return remote_exec::environment_status(&ctx, &input, cloud).await;
        }
        if self.selection.is_none() || owner_request {
            return self.shared(action, &input).await;
        }
        if action == Some("switch") {
            let selection = self
                .selection
                .as_ref()
                .context("Native selection required")?;
            // A one-turn owner selection can temporarily hide a sticky sandbox.
            let was_sandbox = selection.selected()?;
            let result = EnvTool::new().execute(input, ctx).await?;
            if was_sandbox && let Err(error) = selection.save(false) {
                worker::select(&self.session);
                return Err(error);
            }
            return Ok(result);
        }
        if self.workspace.is_some() {
            ensure!(
                matches!(action, Some("list" | "wait")),
                "Use env action=list, status, switch, wait, or sandbox."
            );
        }
        if action == Some("list") && worker::native_recovery(&self.session) {
            worker::refresh_device(&self.session).await;
            let mut result = EnvTool::new().execute(input, ctx).await?;
            let envs = remote_exec::list_envs(&self.session);
            if let Some(workspace) = &self.workspace {
                let inventory = self.pool.devices.list(workspace);
                if !inventory.rows.is_empty() {
                    if envs.is_empty() {
                        result.output.clear();
                    }
                    result
                        .output
                        .push_str("Owner computers (switch with the exact name for this turn):");
                    result.output.push_str(&inventory.rows);
                    result.output.push('\n');
                }
                result.output.push_str(&inventory.warning);
                if inventory.active {
                    return Ok(result);
                }
            }
            if !envs.iter().any(|e| e.active && e.online) {
                if envs.iter().any(|e| e.active) {
                    result.output.push_str("Environment lost. ");
                } else {
                    result.output.push('\n');
                }
                result.output.push_str(if worker::selected(&self.session) {
                    worker::SANDBOX_RECOVERY
                } else {
                    worker::DEVICE_RECOVERY
                });
            }
            return Ok(result);
        }
        EnvTool::new().execute(input, ctx).await
    }
}
