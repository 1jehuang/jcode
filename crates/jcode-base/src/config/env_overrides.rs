use super::*;

impl Config {
    /// Apply environment variable overrides
    #[expect(
        clippy::collapsible_if,
        reason = "Environment override parsing is intentionally explicit and grouped by config area"
    )]
    pub(crate) fn apply_env_overrides(&mut self) {
        if let Ok(endpoint) = jcode_env::var("JCODE_JARVIS_SPEECH_ENDPOINT") {
            // Preserve an explicitly empty value so endpoint validation fails
            // rather than silently changing the selected voice to eSpeak.
            self.jarvis.speech.endpoint = Some(endpoint);
        }
        if let Ok(value) = jcode_env::var("JCODE_BROWSER_HANDOFF") {
            self.tools.browser_handoff = value == "1" || value.eq_ignore_ascii_case("true");
        }
        // Server/operator behavior
        if let Ok(v) = jcode_env::var("JCODE_WAKE_MODE")
            && let Some(parsed) = WakeMode::parse(&v)
        {
            self.server.wake_mode = parsed;
        }
        if let Ok(v) = jcode_env::var("JCODE_TERMINAL_STATUS_OSC9")
            && let Some(parsed) = parse_env_bool(&v)
        {
            self.terminal_status_osc9 = parsed;
        }

        // Keybindings
        if let Ok(v) = jcode_env::var("JCODE_SCROLL_UP_KEY") {
            self.keybindings.scroll_up = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_SCROLL_DOWN_KEY") {
            self.keybindings.scroll_down = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_SCROLL_PAGE_UP_KEY") {
            self.keybindings.scroll_page_up = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_SCROLL_PAGE_DOWN_KEY") {
            self.keybindings.scroll_page_down = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_MODEL_SWITCH_KEY") {
            self.keybindings.model_switch_next = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_MODEL_SWITCH_PREV_KEY") {
            self.keybindings.model_switch_prev = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_EFFORT_INCREASE_KEY") {
            self.keybindings.effort_increase = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_EFFORT_DECREASE_KEY") {
            self.keybindings.effort_decrease = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_SPEED_INCREASE_KEY") {
            self.keybindings.speed_increase = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_SPEED_DECREASE_KEY") {
            self.keybindings.speed_decrease = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_CENTERED_TOGGLE_KEY") {
            self.keybindings.centered_toggle = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_SCROLL_PROMPT_UP_KEY") {
            self.keybindings.scroll_prompt_up = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_SCROLL_PROMPT_DOWN_KEY") {
            self.keybindings.scroll_prompt_down = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_SCROLL_BOOKMARK_KEY") {
            self.keybindings.scroll_bookmark = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_SCROLL_UP_FALLBACK_KEY") {
            self.keybindings.scroll_up_fallback = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_SCROLL_DOWN_FALLBACK_KEY") {
            self.keybindings.scroll_down_fallback = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_WORKSPACE_LEFT_KEY") {
            self.keybindings.workspace_left = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_WORKSPACE_DOWN_KEY") {
            self.keybindings.workspace_down = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_WORKSPACE_UP_KEY") {
            self.keybindings.workspace_up = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_WORKSPACE_RIGHT_KEY") {
            self.keybindings.workspace_right = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_SIDE_PANEL_TOGGLE_KEY") {
            self.keybindings.side_panel_toggle = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_COPY_SELECTION_TOGGLE_KEY") {
            self.keybindings.copy_selection_toggle = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_DIAGRAM_PANE_TOGGLE_KEY") {
            self.keybindings.diagram_pane_toggle = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_DIAGRAM_PANE_VISIBILITY_TOGGLE_KEY") {
            self.keybindings.diagram_pane_visibility_toggle = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_TYPING_SCROLL_LOCK_TOGGLE_KEY") {
            self.keybindings.typing_scroll_lock_toggle = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_DIFF_MODE_CYCLE_KEY") {
            self.keybindings.diff_mode_cycle = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_COMMIT_LOG_KEY") {
            self.keybindings.commit_log = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_INFO_WIDGET_TOGGLE_KEY") {
            self.keybindings.info_widget_toggle = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_NEW_TERMINAL_KEY") {
            self.keybindings.new_terminal = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_VOICE_INPUT_KEY") {
            self.keybindings.voice_input = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_DICTATION_RECORDER") {
            self.dictation.recorder = v;
        }

        // Dictation
        if let Ok(v) = jcode_env::var("JCODE_DICTATION_COMMAND") {
            self.dictation.command = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_DICTATION_MODE")
            && let Ok(mode) = toml::from_str::<crate::protocol::TranscriptMode>(&format!(
                "\"{}\"",
                v.trim().to_ascii_lowercase()
            ))
        {
            self.dictation.mode = mode;
        }
        if let Ok(v) = jcode_env::var("JCODE_DICTATION_KEY") {
            self.dictation.key = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_DICTATION_TIMEOUT_SECS")
            && let Ok(parsed) = v.trim().parse::<u64>()
        {
            self.dictation.timeout_secs = parsed;
        }

        // Tools
        if let Ok(v) = jcode_env::var("JCODE_TOOL_PROFILE") {
            self.tools.profile = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_TOOLS") {
            self.tools.enabled = parse_env_list(&v);
        }
        if let Ok(v) = jcode_env::var("JCODE_DISABLED_TOOLS") {
            self.tools.disabled = parse_env_list(&v);
        }
        if let Ok(v) = jcode_env::var("JCODE_DISABLE_BASE_TOOLS")
            && let Some(parsed) = parse_env_bool(&v)
        {
            self.tools.disable_base_tools = parsed;
        }
        if let Ok(v) = jcode_env::var("JCODE_MCP_TOOLS")
            && let Some(mode) = crate::config::McpToolsMode::parse(&v)
        {
            self.tools.mcp_tools = mode;
        }
        if let Ok(v) = jcode_env::var("JCODE_MCP_TOOLS_TOKEN_THRESHOLD")
            && let Ok(parsed) = v.trim().parse::<usize>()
        {
            self.tools.mcp_tools_token_threshold = parsed;
        }
        if let Ok(v) = jcode_env::var("JCODE_CODEMODE")
            && let Some(parsed) = parse_env_bool(&v)
        {
            self.tools.codemode = parsed;
        }

        // ACP adapter
        if let Ok(v) = jcode_env::var("JCODE_ACP_PROFILE") {
            let trimmed = v.trim().to_ascii_lowercase();
            if matches!(trimmed.as_str(), "standard" | "extended" | "full") {
                self.acp.profile = trimmed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_ACP_TOOL_PROFILE") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                self.acp.tool_profile = trimmed.to_string();
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_ACP_PERMISSION")
            && let Ok(existing) = jcode_env::var("JCODE_CURSOR_ACP_PERMISSION")
        {
            // JCODE_CURSOR_ACP_PERMISSION wins as the more specific runtime knob.
            let trimmed = existing.trim();
            if !trimmed.is_empty() {
                self.acp.permission_mode = trimmed.to_string();
            } else {
                let _ = v; // keep config value as-is
            }
        } else if let Ok(v) = jcode_env::var("JCODE_ACP_PERMISSION") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                self.acp.permission_mode = trimmed.to_string();
            }
        }

        // Display
        if let Ok(v) = jcode_env::var("JCODE_DIFF_MODE") {
            match v.to_lowercase().as_str() {
                "off" | "none" | "0" | "false" => self.display.diff_mode = DiffDisplayMode::Off,
                "inline" | "on" | "1" | "true" => self.display.diff_mode = DiffDisplayMode::Inline,
                "full-inline" | "full_inline" | "fullinline" | "inline-full" | "inline_full"
                | "inlinefull" | "full" => {
                    self.display.diff_mode = DiffDisplayMode::FullInline;
                }
                "file" => self.display.diff_mode = DiffDisplayMode::File,
                _ => {}
            }
        } else if let Ok(v) = jcode_env::var("JCODE_SHOW_DIFFS")
            && let Some(parsed) = parse_env_bool(&v)
        {
            self.display.diff_mode = if parsed {
                DiffDisplayMode::Inline
            } else {
                DiffDisplayMode::Off
            };
        }
        if let Ok(v) = jcode_env::var("JCODE_PIN_IMAGES")
            && let Some(parsed) = parse_env_bool(&v)
        {
            self.display.pin_images = parsed;
        }
        if let Ok(v) = jcode_env::var("JCODE_PIN_TODOS")
            && let Some(parsed) = parse_env_bool(&v)
        {
            self.display.pin_todos = parsed;
        }
        if let Ok(v) = jcode_env::var("JCODE_DISPLAY_CENTERED") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.centered = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_SINGLE_OVERVIEW") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.single_overview = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_OVERVIEW_PINNED") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.overview_pinned = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_QUEUE_MODE") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.queue_mode = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_AUTO_SERVER_RELOAD") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.auto_server_reload = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_MOUSE_CAPTURE") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.mouse_capture = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_DEBUG_SOCKET") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.debug_socket = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_NO_EMOJI")
            && let Some(parsed) = parse_env_bool(&v)
        {
            self.display.emoji = !parsed;
        }
        if let Ok(v) = jcode_env::var("JCODE_SHOW_THINKING") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.show_thinking = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_REASONING_DISPLAY") {
            if let Some(mode) = crate::config::ReasoningDisplayMode::parse(&v) {
                self.display.set_reasoning_display(mode);
            }
        }
        // A front-end default, applied only when the user has not made an
        // explicit choice. The desktop uses this so its transcript shows live
        // thinking out of the box without silently overriding config.
        if !self.display.has_explicit_reasoning_display()
            && let Ok(v) = jcode_env::var("JCODE_DEFAULT_REASONING_DISPLAY")
            && let Some(mode) = crate::config::ReasoningDisplayMode::parse(&v)
        {
            self.display.set_reasoning_display(mode);
        }
        if let Ok(v) = jcode_env::var("JCODE_MARKDOWN_SPACING") {
            match v.trim().to_lowercase().as_str() {
                "compact" => self.display.markdown_spacing = MarkdownSpacingMode::Compact,
                "document" | "doc" => {
                    self.display.markdown_spacing = MarkdownSpacingMode::Document;
                }
                _ => {}
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_IDLE_ANIMATION") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.idle_animation = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_PROMPT_ENTRY_ANIMATION") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.prompt_entry_animation = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_DISABLED_ANIMATIONS") {
            self.display.disabled_animations = parse_env_list(&v);
        }
        if let Ok(v) = jcode_env::var("JCODE_ACTIVE_SESSIONS_MANAGER") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.active_sessions_manager = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_EXTERNAL_SESSIONS") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.external_sessions = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_RESUME_PROJECT_SCOPE") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.resume_project_scope = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_RESUME_TIME") {
            if let Some(parsed) = super::ResumeTimeMode::parse(&v) {
                self.display.resume_time = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_RESUME_OPEN_ELSEWHERE") {
            if let Some(parsed) = super::ResumeOpenElsewhere::parse(&v) {
                self.display.resume_open_elsewhere = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_PERFORMANCE") {
            let trimmed = v.trim().to_lowercase();
            if matches!(trimmed.as_str(), "auto" | "full" | "reduced" | "minimal") {
                self.display.performance = trimmed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_ANIMATION_FPS") {
            if let Ok(fps) = v.trim().parse::<u32>() {
                self.display.animation_fps = fps.clamp(1, 120);
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_REDRAW_FPS") {
            if let Ok(fps) = v.trim().parse::<u32>() {
                self.display.redraw_fps = fps.clamp(1, 120);
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_COPY_BADGE_ALT_LABEL") {
            self.display.copy_badge_alt_label = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_COMPACT_NOTIFICATIONS") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.compact_notifications = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_SHOW_AGENTGREP_OUTPUT") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.show_agentgrep_output = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_SHOW_BASH_OUTPUT") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.show_bash_output = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_TOOL_CALL_DETAILS") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.tool_call_details = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_LATEX_RENDERING")
            && let Some(mode) = LatexRenderingMode::parse(&v)
        {
            self.display.latex_rendering = mode;
        }
        if let Ok(v) = jcode_env::var("JCODE_CHAT_NATIVE_SCROLLBAR") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.native_scrollbars.chat = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_SIDE_PANEL_NATIVE_SCROLLBAR") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.display.native_scrollbars.side_panel = parsed;
            }
        }

        // Features
        if let Ok(v) = jcode_env::var("JCODE_MEMORY_ENABLED") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.features.memory = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_SWARM_ENABLED") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.features.swarm = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_ENABLE_MERMAID") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.features.mermaid = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_CHECK_UPDATES") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.features.check_updates = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_AUTO_POKE") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.features.auto_poke = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_MESSAGE_TIMESTAMPS") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.features.message_timestamps = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_PERSIST_MEMORY_INJECTIONS") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.features.persist_memory_injections = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_KV_CACHE_MISS_NOTICES") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.features.kv_cache_miss_notices = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_OUTPUT_FOLDING") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.features.output_folding = parsed;
            }
        }

        if let Ok(v) = jcode_env::var("JCODE_DECISIONS") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.features.decisions = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_DECISION_TIMEOUT_SECS")
            && let Ok(parsed) = v.trim().parse::<u64>()
        {
            self.features.decision_timeout_secs = parsed;
        }
        if let Ok(v) = jcode_env::var("JCODE_UPDATE_CHANNEL")
            && let Some(channel) = UpdateChannel::parse(&v)
        {
            self.features.update_channel = channel;
        }

        // Agents (spawned helper sessions)
        if let Ok(v) = jcode_env::var("JCODE_SWARM_MODEL") {
            let trimmed = v.trim();
            self.agents.swarm_model = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Ok(v) = jcode_env::var("JCODE_SWARM_EFFORT") {
            let trimmed = v.trim();
            self.agents.swarm_effort = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Ok(value) = jcode_env::var("JCODE_SWARM_ROOT_EFFORT") {
            let value = value.trim();
            self.agents.swarm_root_effort = (!value.is_empty()).then(|| value.to_string());
        }
        if let Ok(v) = jcode_env::var("JCODE_SWARM_SPAWN_MODE") {
            if let Some(parsed) = SwarmSpawnMode::parse(&v) {
                self.agents.swarm_spawn_mode = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_SWARM_MAX_CONCURRENT_AGENTS") {
            if let Ok(parsed) = v.trim().parse::<usize>() {
                self.agents.swarm_max_concurrent_agents = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_SWARM_STALL_AFTER_SECS") {
            if let Ok(parsed) = v.trim().parse::<u64>() {
                self.agents.swarm_stall_after_secs = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_SWARM_STALL_NUDGE") {
            match v.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => self.agents.swarm_stall_nudge = true,
                "0" | "false" | "no" | "off" => self.agents.swarm_stall_nudge = false,
                _ => {}
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_MEMORY_JEV_PROVIDER") {
            self.agents.memory_jev_provider = v.trim().to_ascii_lowercase();
        }
        for (key, target) in [
            ("JCODE_MEMORY_JEV_MODEL", &mut self.agents.memory_jev_model),
            (
                "JCODE_BROWSER_JEV_MODEL",
                &mut self.agents.browser_jev_model,
            ),
            ("JCODE_VOICE_JEV_MODEL", &mut self.agents.voice_jev_model),
        ] {
            if let Ok(value) = jcode_env::var(key) {
                let value = value.trim();
                *target = (!value.is_empty()).then(|| value.to_string());
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_MEMORY_MODEL") {
            let trimmed = v.trim();
            self.agents.memory_model = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Ok(v) = jcode_env::var("JCODE_MEMORY_EFFORT") {
            let trimmed = v.trim();
            self.agents.memory_effort = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Ok(v) = jcode_env::var("JCODE_MEMORY_SIDECAR_ENABLED") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.agents.memory_sidecar_enabled = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_MEMORY_SIDECAR_BACKEND") {
            let trimmed = v.trim();
            self.agents.memory_sidecar_backend = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Ok(v) = jcode_env::var("JCODE_MEMORY_SIDECAR_FALLBACK") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                self.agents.memory_sidecar_fallback = trimmed.to_string();
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_MEMORY_EMBEDDING_BACKEND") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                self.agents.memory_embedding_backend = trimmed.to_string();
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_MEMORY_EMBEDDING_MODEL") {
            let trimmed = v.trim();
            self.agents.memory_embedding_model = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Ok(v) = jcode_env::var("JCODE_MEMORY_EMBEDDING_BASE_URL") {
            let trimmed = v.trim();
            self.agents.memory_embedding_base_url = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Ok(v) = jcode_env::var("JCODE_MEMORY_EMBEDDING_DIM") {
            if let Ok(parsed) = v.trim().parse::<usize>() {
                self.agents.memory_embedding_dim = Some(parsed);
            }
        }

        // Terminal spawning
        if let Ok(v) = jcode_env::var("JCODE_SPAWN_HOOK") {
            let trimmed = v.trim();
            // An explicitly empty env value disables a config-file hook.
            self.terminal.spawn_hook = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }
        if let Ok(v) = jcode_env::var("JCODE_FOCUS_HOOK") {
            let trimmed = v.trim();
            // An explicitly empty env value disables a config-file hook.
            self.terminal.focus_hook = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }

        // Lifecycle hooks. Empty env values disable config-file hooks.
        fn hook_env_override(slot: &mut Option<HookCommands>, key: &str) {
            if let Ok(v) = jcode_env::var(key) {
                let trimmed = v.trim();
                *slot = if trimmed.is_empty() {
                    None
                } else if trimmed.starts_with('[') {
                    #[derive(serde::Deserialize)]
                    struct HookOverride {
                        commands: HookCommands,
                    }

                    toml::from_str::<HookOverride>(&format!("commands = {trimmed}"))
                        .map(|parsed| parsed.commands)
                        .ok()
                        .or_else(|| Some(HookCommands::one(trimmed)))
                } else {
                    Some(HookCommands::one(trimmed))
                };
            }
        }
        hook_env_override(&mut self.hooks.turn_start, "JCODE_HOOK_TURN_START");
        hook_env_override(&mut self.hooks.turn_end, "JCODE_HOOK_TURN_END");
        hook_env_override(&mut self.hooks.session_start, "JCODE_HOOK_SESSION_START");
        hook_env_override(&mut self.hooks.session_end, "JCODE_HOOK_SESSION_END");
        hook_env_override(&mut self.hooks.pre_tool, "JCODE_HOOK_PRE_TOOL");
        hook_env_override(
            &mut self.hooks.pre_tool_transform,
            "JCODE_HOOK_PRE_TOOL_TRANSFORM",
        );
        if let Ok(v) = jcode_env::var("JCODE_HOOK_PRE_TOOL_TRANSFORM_TIMEOUT_MS")
            && let Ok(parsed) = v.trim().parse::<u64>()
        {
            self.hooks.pre_tool_transform_timeout_ms = parsed;
        }
        hook_env_override(&mut self.hooks.post_tool, "JCODE_HOOK_POST_TOOL");
        hook_env_override(
            &mut self.hooks.post_tool_feedback,
            "JCODE_HOOK_POST_TOOL_FEEDBACK",
        );
        if let Ok(v) = jcode_env::var("JCODE_HOOK_POST_TOOL_FEEDBACK_TIMEOUT_MS")
            && let Ok(parsed) = v.trim().parse::<u64>()
        {
            self.hooks.post_tool_feedback_timeout_ms = parsed;
        }
        if let Ok(v) = jcode_env::var("JCODE_HOOK_PRE_TOOL_TIMEOUT_MS") {
            if let Ok(parsed) = v.trim().parse::<u64>() {
                self.hooks.pre_tool_timeout_ms = parsed;
            }
        }

        // Web search
        if let Ok(v) = jcode_env::var("JCODE_WEBSEARCH_ENGINE")
            && let Some(engine) = WebSearchEngine::parse(&v)
        {
            self.websearch.engine = engine;
        }
        if let Ok(v) = jcode_env::var("JCODE_WEBSEARCH_FALLBACK_ENGINES") {
            let engines = parse_env_list(&v)
                .into_iter()
                .filter_map(|item| WebSearchEngine::parse(&item))
                .collect::<Vec<_>>();
            if !engines.is_empty() {
                self.websearch.fallback_engines = engines;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_BING_API_KEY")
            && !v.trim().is_empty()
        {
            self.websearch.bing_api_key = Some(v);
        }
        if let Ok(v) = jcode_env::var("JCODE_BING_API_KEY_ENV")
            && !v.trim().is_empty()
        {
            self.websearch.bing_api_key_env = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_BING_MARKET")
            && !v.trim().is_empty()
        {
            self.websearch.bing_market = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_SEARXNG_URL")
            && !v.trim().is_empty()
        {
            self.websearch.searxng_url = Some(v);
        }
        if let Ok(v) = jcode_env::var("JCODE_WEBSEARCH_PREFER_NATIVE")
            && let Some(parsed) = parse_env_bool(&v)
        {
            self.websearch.prefer_native = parsed;
        }
        if let Ok(v) = jcode_env::var("JCODE_WEBSEARCH_NATIVE_MAX_USES")
            && let Ok(parsed) = v.trim().parse::<u32>()
        {
            self.websearch.native_max_uses = (parsed > 0).then_some(parsed);
        }
        if let Ok(v) = jcode_env::var("JCODE_WEBSEARCH_NATIVE_ALLOWED_DOMAINS") {
            self.websearch.native_allowed_domains = parse_env_list(&v);
        }
        if let Ok(v) = jcode_env::var("JCODE_WEBSEARCH_NATIVE_BLOCKED_DOMAINS") {
            self.websearch.native_blocked_domains = parse_env_list(&v);
        }

        if let Ok(v) = jcode_env::var("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES") {
            let mut source_ids = Vec::new();
            let mut source_paths = Vec::new();
            for value in parse_env_list(&v) {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if trimmed.contains('|') {
                    source_paths.push(trimmed.to_ascii_lowercase());
                } else {
                    source_ids.push(trimmed.to_ascii_lowercase());
                }
            }
            self.auth.trusted_external_sources = source_ids;
            self.auth.trusted_external_source_paths = source_paths;
        }

        // Autoreview
        if let Ok(v) = jcode_env::var("JCODE_AUTOREVIEW_ENABLED") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.autoreview.enabled = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_AUTOREVIEW_MODEL") {
            let trimmed = v.trim();
            self.autoreview.model = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }

        // Autojudge
        if let Ok(v) = jcode_env::var("JCODE_AUTOJUDGE_ENABLED") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.autojudge.enabled = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_AUTOJUDGE_MODEL") {
            let trimmed = v.trim();
            self.autojudge.model = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }

        // Ambient
        if let Ok(v) = jcode_env::var("JCODE_AMBIENT_ENABLED") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.ambient.enabled = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_AMBIENT_PROVIDER") {
            self.ambient.provider = Some(v);
        }
        if let Ok(v) = jcode_env::var("JCODE_AMBIENT_MODEL") {
            self.ambient.model = Some(v);
        }
        if let Ok(v) = jcode_env::var("JCODE_AMBIENT_MIN_INTERVAL") {
            if let Ok(parsed) = v.trim().parse::<u32>() {
                self.ambient.min_interval_minutes = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_AMBIENT_MAX_INTERVAL") {
            if let Ok(parsed) = v.trim().parse::<u32>() {
                self.ambient.max_interval_minutes = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_AMBIENT_PROACTIVE") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.ambient.proactive_work = parsed;
            }
        }

        // Safety / notifications
        if let Ok(v) = jcode_env::var("JCODE_NTFY_TOPIC") {
            self.safety.ntfy_topic = Some(v);
        }
        if let Ok(v) = jcode_env::var("JCODE_NTFY_SERVER") {
            self.safety.ntfy_server = v;
        }
        if let Ok(v) = jcode_env::var("JCODE_SMTP_PASSWORD") {
            self.safety.email_password = Some(v);
        }
        if let Ok(v) = jcode_env::var("JCODE_EMAIL_TO") {
            self.safety.email_to = Some(v);
            self.safety.email_enabled = true;
        }
        if let Ok(v) = jcode_env::var("JCODE_IMAP_HOST") {
            self.safety.email_imap_host = Some(v);
        }
        if let Ok(v) = jcode_env::var("JCODE_EMAIL_REPLY_ENABLED") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.safety.email_reply_enabled = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_TELEGRAM_BOT_TOKEN") {
            self.safety.telegram_bot_token = Some(v);
            self.safety.telegram_enabled = true;
        }
        if let Ok(v) = jcode_env::var("JCODE_TELEGRAM_CHAT_ID") {
            self.safety.telegram_chat_id = Some(v);
        }
        if let Ok(v) = jcode_env::var("JCODE_TELEGRAM_REPLY_ENABLED") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.safety.telegram_reply_enabled = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_DISCORD_BOT_TOKEN") {
            self.safety.discord_bot_token = Some(v);
            self.safety.discord_enabled = true;
        }
        if let Ok(v) = jcode_env::var("JCODE_DISCORD_CHANNEL_ID") {
            self.safety.discord_channel_id = Some(v);
        }
        if let Ok(v) = jcode_env::var("JCODE_DISCORD_BOT_USER_ID") {
            self.safety.discord_bot_user_id = Some(v);
        }
        if let Ok(v) = jcode_env::var("JCODE_DISCORD_REPLY_ENABLED") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.safety.discord_reply_enabled = parsed;
            }
        }
        // Jade cloud relay channel
        if let Ok(v) = jcode_env::var("JCODE_JADE_RELAY_API_BASE") {
            self.safety.jade_relay_api_base = Some(v);
        }
        if let Ok(v) = jcode_env::var("JCODE_JADE_RELAY_TOKEN") {
            self.safety.jade_relay_token = Some(v);
            self.safety.jade_relay_enabled = true;
        }
        if let Ok(v) = jcode_env::var("JCODE_JADE_RELAY_TOKEN_ID") {
            self.safety.jade_relay_token_id = Some(v);
        }
        if let Ok(v) = jcode_env::var("JCODE_JADE_RELAY_USER_ID") {
            self.safety.jade_relay_user_id = Some(v);
        }
        if let Ok(v) = jcode_env::var("JCODE_JADE_RELAY_SESSION_ID") {
            self.safety.jade_relay_session_id = Some(v);
        }
        if let Ok(v) = jcode_env::var("JCODE_JADE_RELAY_ENABLED") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.safety.jade_relay_enabled = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_JADE_RELAY_REPLY_ENABLED") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.safety.jade_relay_reply_enabled = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_JADE_RELAY_LAUNCH_ENABLED") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.safety.jade_relay_launch_enabled = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_JADE_RELAY_LAUNCH_WORKING_DIR") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                self.safety.jade_relay_launch_working_dir = Some(trimmed.to_string());
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_AMBIENT_VISIBLE") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.ambient.visible = parsed;
            }
        }

        // Gateway (iOS/web)
        if let Ok(v) = jcode_env::var("JCODE_GATEWAY_ENABLED") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.gateway.enabled = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_GATEWAY_PORT") {
            if let Ok(parsed) = v.trim().parse::<u16>() {
                self.gateway.port = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_GATEWAY_BIND_ADDR") {
            let trimmed = v.trim();
            if !trimmed.is_empty() {
                self.gateway.bind_addr = trimmed.to_string();
            }
        }

        if let Ok(v) = jcode_env::var("JCODE_HIBERNATION_IDLE_SECS") {
            if let Ok(seconds) = v.trim().parse::<u64>() {
                self.session.hibernation_idle_secs = seconds;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_HIBERNATION_MODE") {
            if let Some(mode) = jcode_config_types::HibernationMode::parse(&v) {
                self.session.hibernation_mode = mode;
            }
        }

        // Power management
        if let Ok(v) = jcode_env::var("JCODE_PREVENT_SLEEP_WHILE_STREAMING") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.power.prevent_sleep_while_streaming = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_BLOCK_LID_CLOSE") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.power.block_lid_close = parsed;
            }
        }

        // Provider
        if let Ok(v) = jcode_env::var("JCODE_MODEL") {
            self.provider.default_model = Some(v);
        }
        if let Ok(v) = jcode_env::var("JCODE_PROVIDER") {
            let trimmed = v.trim().to_lowercase();
            if !trimmed.is_empty() {
                self.provider.default_provider = Some(trimmed);
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_OPENAI_REASONING_EFFORT") {
            let trimmed = v.trim().to_string();
            if !trimmed.is_empty() {
                self.provider.openai_reasoning_effort = Some(trimmed);
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_ANTHROPIC_REASONING_EFFORT") {
            let trimmed = v.trim().to_string();
            if !trimmed.is_empty() {
                self.provider.anthropic_reasoning_effort = Some(trimmed);
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_OPENAI_TRANSPORT") {
            let trimmed = v.trim().to_string();
            if !trimmed.is_empty() {
                self.provider.openai_transport = Some(trimmed);
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_OPENAI_SERVICE_TIER") {
            let trimmed = v.trim().to_string();
            if !trimmed.is_empty() {
                self.provider.openai_service_tier = Some(trimmed);
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_OPENAI_NATIVE_COMPACTION_MODE") {
            let trimmed = v.trim().to_ascii_lowercase();
            if !trimmed.is_empty() {
                self.provider.openai_native_compaction_mode = trimmed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_OPENAI_NATIVE_COMPACTION_THRESHOLD_TOKENS") {
            if let Ok(parsed) = v.trim().parse::<usize>() {
                if parsed > 0 {
                    self.provider.openai_native_compaction_threshold_tokens = parsed;
                }
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_PRESERVE_REASONING_CONTEXT") {
            if let Some(parsed) = parse_env_bool(&v) {
                self.provider.preserve_reasoning_context = parsed;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_CROSS_PROVIDER_FAILOVER") {
            if let Some(mode) = CrossProviderFailoverMode::parse(&v) {
                self.provider.cross_provider_failover = mode;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_SAME_PROVIDER_ACCOUNT_FAILOVER") {
            if let Some(enabled) = parse_env_bool(&v) {
                self.provider.same_provider_account_failover = enabled;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_STREAM_IDLE_TIMEOUT_SECS") {
            if let Ok(parsed) = v.trim().parse::<u64>() {
                if parsed > 0 {
                    self.provider.stream_idle_timeout_secs = parsed;
                }
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_MAX_RETRIES")
            && let Ok(parsed) = v.trim().parse::<u32>()
            && parsed > 0
        {
            self.provider.max_retries = parsed;
        }
        if let Ok(v) = jcode_env::var("JCODE_RETRY_BACKOFF_CAP_SECS")
            && let Ok(parsed) = v.trim().parse::<u64>()
            && parsed > 0
        {
            self.provider.retry_backoff_cap_secs = parsed;
        }
        if let Ok(v) = jcode_env::var("JCODE_REQUEST_COMPRESSION")
            && !v.trim().is_empty()
        {
            self.provider.request_compression = v.trim().to_ascii_lowercase();
        }

        if let Ok(v) = jcode_env::var("JCODE_RISK_GATE_ENABLED") {
            // Match the bash gate (env_allows_gate): only explicit falsy
            // spellings disable; truthy and unrecognized values keep it on.
            self.provider.risk_gate_enabled = risk_gate::env_allows_gate(&v);
        }
        if let Ok(v) = jcode_env::var("JCODE_AUTO_RETRY_BASE_DELAY_SECS") {
            if let Ok(parsed) = v.trim().parse::<u64>() {
                self.provider.auto_retry_base_delay_secs =
                    jcode_config_types::clamp_auto_retry_base_delay_secs(parsed);
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_AUTO_RETRY_ENABLED") {
            if let Some(enabled) = parse_env_bool(&v) {
                self.provider.auto_retry_enabled = enabled;
            }
        }
        if let Ok(v) = jcode_env::var("JCODE_AUTO_RETRY_MAX_ATTEMPTS") {
            if let Ok(parsed) = v.trim().parse::<u8>() {
                if parsed > 0 {
                    self.provider.auto_retry_max_attempts = parsed;
                }
            }
        }
        // Copilot premium mode: env var overrides config
        // If set in config but not in env, propagate config -> env
        if let Ok(v) = jcode_env::var("JCODE_COPILOT_PREMIUM") {
            self.provider.copilot_premium = Some(v);
        } else if let Some(ref mode) = self.provider.copilot_premium {
            let env_val = match mode.as_str() {
                "zero" | "0" => "0",
                "one" | "1" => "1",
                _ => "",
            };
            if !env_val.is_empty() {
                crate::env::set_var("JCODE_COPILOT_PREMIUM", env_val);
            }
        }

        // Explicit environment overrides win, but never export config values:
        // self-written env would mask subsequent config edits/removals.
        if let Ok(v) = jcode_env::var("JCODE_GEMINI_FORCE_OAUTH") {
            self.provider.gemini_force_oauth = parse_env_bool(&v).unwrap_or(false);
        }

        if let Ok(v) = jcode_env::var("GOOGLE_CLOUD_PROJECT")
            .or_else(|_| jcode_env::var("GOOGLE_CLOUD_PROJECT_ID"))
        {
            let v = v.trim();
            if !v.is_empty() {
                self.provider.gemini_project = Some(v.to_string());
            }
        }
    }
}

/// Single source of truth for `JCODE_RISK_GATE_ENABLED` parsing.
///
/// Truthy/falsy spellings and garbage semantics match the historical
/// `parse_env_bool` behavior exactly: recognized falsy values disable the
/// gate, anything else keeps it on.
pub mod risk_gate {
    /// Accepted truthy spellings (trimmed, case-insensitive).
    pub const TRUTHY: &[&str] = &["1", "true", "yes", "on"];
    /// Accepted falsy spellings (trimmed, case-insensitive).
    pub const FALSY: &[&str] = &["0", "false", "no", "off"];

    /// Parse a `JCODE_RISK_GATE_ENABLED` value: `Some(true/false)` for a
    /// recognized spelling, `None` otherwise.
    pub fn parse_env_value(raw: &str) -> Option<bool> {
        let normalized = raw.trim().to_lowercase();
        if TRUTHY.contains(&normalized.as_str()) {
            Some(true)
        } else if FALSY.contains(&normalized.as_str()) {
            Some(false)
        } else {
            None
        }
    }

    /// The raw `JCODE_RISK_GATE_ENABLED` value if set.
    pub fn env_override_raw() -> Option<String> {
        jcode_env::var("JCODE_RISK_GATE_ENABLED").ok()
    }

    /// The effective gate decision for an env value: explicit falsy spellings
    /// disable the gate; truthy spellings and anything unrecognized keep it on
    /// (the historical behavior of the bash gate and the /settings display).
    pub fn env_allows_gate(raw: &str) -> bool {
        !FALSY.contains(&raw.trim().to_lowercase().as_str())
    }

    /// `Some(enabled)` when the raw env value is a recognized spelling, else
    /// `None`. Kept for callers that need strict parsing; the gate decision
    /// itself uses [`env_allows_gate`] so config and the bash gate agree.
    pub fn env_override(raw: &str) -> Option<bool> {
        parse_env_value(raw)
    }
}

fn parse_env_bool(raw: &str) -> Option<bool> {
    risk_gate::parse_env_value(raw)
}

fn parse_env_list(raw: &str) -> Vec<String> {
    raw.split([',', '\n'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(ToString::to_string)
        .collect()
}

#[cfg(test)]
mod risk_gate_tests {
    use super::risk_gate;

    #[test]
    fn parses_truthy_and_falsy_spellings_case_insensitively() {
        for (raw, expected) in [
            ("1", Some(true)),
            ("TRUE", Some(true)),
            (" yes ", Some(true)),
            ("On", Some(true)),
            ("0", Some(false)),
            ("False", Some(false)),
            (" NO ", Some(false)),
            ("Off", Some(false)),
        ] {
            assert_eq!(risk_gate::parse_env_value(raw), expected, "{raw:?}");
        }
    }

    #[test]
    fn unrecognized_values_do_not_parse_but_keep_the_gate_on() {
        for raw in ["", "garbage", "2", "enabled"] {
            assert_eq!(risk_gate::parse_env_value(raw), None, "{raw:?}");
            assert!(risk_gate::env_allows_gate(raw), "{raw:?}");
        }
    }
}
