use super::helpers::{picker_route_selection};
use super::*;
use crate::config::{WorkBilling, WorkDirect, WorkMode, WorkProfile, WorkRouting};
use crate::tui::{
    InlineInteractiveState, PickerAction, PickerEntry, PickerKind, PickerOption,
    WorkModePickerAction, WorkModeSettingTarget,
};

fn work_mode_entry(
    name: impl Into<String>,
    value: impl Into<String>,
    api_method: impl Into<String>,
    detail: impl Into<String>,
    action: WorkModePickerAction,
    is_current: bool,
    recommended: bool,
) -> PickerEntry {
    PickerEntry {
        name: name.into(),
        options: vec![PickerOption {
            provider: value.into(),
            api_method: api_method.into(),
            available: true,
            detail: detail.into(),
            estimated_reference_cost_micros: None,
        }],
        action: PickerAction::WorkMode(action),
        selected_option: 0,
        is_current,
        is_default: false,
        is_favorite: false,
        recommended,
        recommendation_rank: usize::MAX,
        usage_score: 0,
        old: false,
        created_date: None,
        effort: None,
    }
}

pub(crate) fn work_mode_clear_args(target: WorkModeSettingTarget) -> Vec<String> {
    match target {
        WorkModeSettingTarget::Lead => vec!["set".into(), "lead".into(), "current".into()],
        WorkModeSettingTarget::WorkerPool => {
            vec!["set".into(), "worker-pool".into(), "clear".into()]
        }
        WorkModeSettingTarget::FallbackLeads => {
            vec!["set".into(), "fallback-leads".into(), "clear".into()]
        }
        _ => Vec::new(),
    }
}

pub(crate) fn work_mode_route_args_from_entry(
    target: WorkModeSettingTarget,
    entry: &PickerEntry,
) -> Vec<String> {
    let route = &entry.options[entry.selected_option];
    let selection = picker_route_selection(entry, route);
    let selector = format!("{}::{}", selection.api_method, selection.routed_model_spec());
    match target {
        WorkModeSettingTarget::Lead => vec!["set".into(), "lead".into(), selector],
        WorkModeSettingTarget::WorkerPool | WorkModeSettingTarget::FallbackLeads => {
            let cfg = crate::config::Config::load().agents.work_mode;
            let (key, mut list) = match target {
                WorkModeSettingTarget::WorkerPool => ("worker-pool", cfg.worker_pool),
                WorkModeSettingTarget::FallbackLeads => ("fallback-leads", cfg.fallback_leads),
                _ => unreachable!(),
            };
            if let Some(pos) = list.iter().position(|item| item == &selector) {
                list.remove(pos);
            } else {
                list.push(selector);
            }
            if list.is_empty() {
                vec!["set".into(), key.into(), "clear".into()]
            } else {
                let mut args = vec!["set".into(), key.into()];
                args.extend(list);
                args
            }
        }
        _ => Vec::new(),
    }
}

impl App {
    pub(crate) fn open_work_mode_picker(&mut self) {
        if crate::tui::app::commands_dispatch::ssh_local_action_blocked(
            self,
            "Work-mode configuration",
        ) {
            return;
        }
        let cfg = crate::config::Config::load().agents.work_mode;
        let pool_summary = if cfg.worker_pool.is_empty() {
            "auto".to_string()
        } else {
            format!("{} route(s)", cfg.worker_pool.len())
        };
        let pool_detail = if cfg.worker_pool.is_empty() {
            "Automatic across available models".to_string()
        } else {
            cfg.worker_pool.join(", ")
        };
        let fallback_summary = if cfg.fallback_leads.is_empty() {
            "none".to_string()
        } else {
            format!("{} route(s)", cfg.fallback_leads.len())
        };
        let fallback_detail = if cfg.fallback_leads.is_empty() {
            "Optional backup Lead routes on quota limit".to_string()
        } else {
            cfg.fallback_leads.join(", ")
        };

        let entries = vec![
            work_mode_entry(
                "auto · Auto Mode",
                if cfg.mode == WorkMode::Auto {
                    "active"
                } else {
                    "switch"
                },
                "/work-mode auto",
                "Selects Single, Multi, or Team dynamically for quality, cost, and quota",
                WorkModePickerAction::ApplyArgs(vec!["auto".into()]),
                cfg.mode == WorkMode::Auto,
                true,
            ),
            work_mode_entry(
                "multi · Multi-Agent",
                if cfg.mode == WorkMode::Multi {
                    "active"
                } else {
                    "switch"
                },
                "/work-mode multi",
                "Lead + scoped Workers + automatic quota failover",
                WorkModePickerAction::ApplyArgs(vec!["multi".into()]),
                cfg.mode == WorkMode::Multi,
                false,
            ),
            work_mode_entry(
                "single · Solo Agent",
                if cfg.mode == WorkMode::Single {
                    "active"
                } else {
                    "switch"
                },
                "/work-mode single",
                "Direct execution in one session, no background workers",
                WorkModePickerAction::ApplyArgs(vec!["single".into()]),
                cfg.mode == WorkMode::Single,
                false,
            ),
            work_mode_entry(
                "team · Legacy Swarm",
                if cfg.mode == WorkMode::Team {
                    "active"
                } else {
                    "switch"
                },
                "/work-mode team",
                "Classic swarm + todo lanes coordinator",
                WorkModePickerAction::ApplyArgs(vec!["team".into()]),
                cfg.mode == WorkMode::Team,
                false,
            ),
            work_mode_entry(
                "Run status",
                "models and checks",
                "status",
                "Inspect active or last Lead, Worker routes, and verification results",
                WorkModePickerAction::ApplyArgs(vec!["status".into()]),
                false,
                false,
            ),
            work_mode_entry(
                "Lead model",
                cfg.lead.as_deref().unwrap_or("current"),
                "set lead",
                "Pick Lead model or use current session model",
                WorkModePickerAction::OpenSetting(WorkModeSettingTarget::Lead),
                false,
                false,
            ),
            work_mode_entry(
                "Worker pool",
                pool_summary,
                "set worker-pool",
                pool_detail,
                WorkModePickerAction::OpenSetting(WorkModeSettingTarget::WorkerPool),
                false,
                false,
            ),
            work_mode_entry(
                "Fallback leads",
                fallback_summary,
                "set fallback-leads",
                fallback_detail,
                WorkModePickerAction::OpenSetting(WorkModeSettingTarget::FallbackLeads),
                false,
                false,
            ),
            work_mode_entry(
                "Profile",
                cfg.profile.to_string(),
                "set profile",
                "Worker selection preference (balanced / economy / quality)",
                WorkModePickerAction::OpenSetting(WorkModeSettingTarget::Profile),
                false,
                false,
            ),
            work_mode_entry(
                "Routing",
                cfg.routing.to_string(),
                "set routing",
                "Automatic worker selection or manual route per task",
                WorkModePickerAction::OpenSetting(WorkModeSettingTarget::Routing),
                false,
                false,
            ),
            work_mode_entry(
                "Billing",
                cfg.billing.to_string(),
                "set billing",
                "Allowed worker route billing policy",
                WorkModePickerAction::OpenSetting(WorkModeSettingTarget::Billing),
                false,
                false,
            ),
            work_mode_entry(
                "Direct mode",
                cfg.direct.to_string(),
                "set direct",
                "Adaptive direct work or Lead-only coordination",
                WorkModePickerAction::OpenSetting(WorkModeSettingTarget::Direct),
                false,
                false,
            ),
            work_mode_entry(
                "Dynamic switching",
                if cfg.dynamic_switching { "on" } else { "off" },
                "set dynamic-switching",
                "Allow Auto Mode to switch Single/Multi/Team at safe checkpoints",
                WorkModePickerAction::OpenSetting(WorkModeSettingTarget::DynamicSwitching),
                false,
                false,
            ),
            work_mode_entry(
                "Allow escalation",
                if cfg.allow_escalation { "on" } else { "off" },
                "set allow-escalation",
                "Allow workers to fall back outside configured worker pool",
                WorkModePickerAction::OpenSetting(WorkModeSettingTarget::AllowEscalation),
                false,
                false,
            ),
        ];

        let selected = entries
            .iter()
            .position(|entry| entry.is_current)
            .unwrap_or(0);
        self.inline_view_state = None;
        self.inline_interactive_state = Some(InlineInteractiveState {
            kind: PickerKind::Model,
            filtered: (0..entries.len()).collect(),
            entries,
            selected,
            column: 0,
            filter: String::new(),
            preview: false,
        });
        self.input.clear();
        self.cursor_pos = 0;
    }

    pub(crate) fn open_work_mode_setting_picker(&mut self, target: WorkModeSettingTarget) {
        if matches!(
            target,
            WorkModeSettingTarget::Lead
                | WorkModeSettingTarget::WorkerPool
                | WorkModeSettingTarget::FallbackLeads
        ) {
            self.open_work_mode_route_picker(target);
            return;
        }
        let cfg = crate::config::Config::load().agents.work_mode;
        let mut entries = match target {
            WorkModeSettingTarget::Profile => vec![
                work_mode_entry(
                    "balanced",
                    "profile",
                    "set profile balanced",
                    "Balance cost, reliability, and latency",
                    WorkModePickerAction::ApplyArgs(vec![
                        "set".into(),
                        "profile".into(),
                        "balanced".into(),
                    ]),
                    cfg.profile == WorkProfile::Balanced,
                    true,
                ),
                work_mode_entry(
                    "economy",
                    "profile",
                    "set profile economy",
                    "Prefer free and lowest-cost healthy routes",
                    WorkModePickerAction::ApplyArgs(vec![
                        "set".into(),
                        "profile".into(),
                        "economy".into(),
                    ]),
                    cfg.profile == WorkProfile::Economy,
                    false,
                ),
                work_mode_entry(
                    "quality",
                    "profile",
                    "set profile quality",
                    "Prefer highest-capability routes for complex work",
                    WorkModePickerAction::ApplyArgs(vec![
                        "set".into(),
                        "profile".into(),
                        "quality".into(),
                    ]),
                    cfg.profile == WorkProfile::Quality,
                    false,
                ),
            ],
            WorkModeSettingTarget::Routing => vec![
                work_mode_entry(
                    "automatic",
                    "routing",
                    "set routing automatic",
                    "Lead picks healthy routes automatically",
                    WorkModePickerAction::ApplyArgs(vec![
                        "set".into(),
                        "routing".into(),
                        "automatic".into(),
                    ]),
                    cfg.routing == WorkRouting::Automatic,
                    true,
                ),
                work_mode_entry(
                    "manual",
                    "routing",
                    "set routing manual",
                    "Require explicit route per delegated task",
                    WorkModePickerAction::ApplyArgs(vec![
                        "set".into(),
                        "routing".into(),
                        "manual".into(),
                    ]),
                    cfg.routing == WorkRouting::Manual,
                    false,
                ),
            ],
            WorkModeSettingTarget::Billing => vec![
                work_mode_entry(
                    "authorized",
                    "billing",
                    "set billing authorized",
                    "Use any authenticated provider route",
                    WorkModePickerAction::ApplyArgs(vec![
                        "set".into(),
                        "billing".into(),
                        "authorized".into(),
                    ]),
                    cfg.billing == WorkBilling::Authorized,
                    true,
                ),
                work_mode_entry(
                    "subscription-only",
                    "billing",
                    "set billing subscription-only",
                    "Restrict workers to subscription / included-quota routes",
                    WorkModePickerAction::ApplyArgs(vec![
                        "set".into(),
                        "billing".into(),
                        "subscription-only".into(),
                    ]),
                    cfg.billing == WorkBilling::SubscriptionOnly,
                    false,
                ),
                work_mode_entry(
                    "free-only",
                    "billing",
                    "set billing free-only",
                    "Restrict workers to zero-cost routes",
                    WorkModePickerAction::ApplyArgs(vec![
                        "set".into(),
                        "billing".into(),
                        "free-only".into(),
                    ]),
                    cfg.billing == WorkBilling::FreeOnly,
                    false,
                ),
            ],
            WorkModeSettingTarget::Direct => vec![
                work_mode_entry(
                    "adaptive",
                    "direct",
                    "set direct adaptive",
                    "Lead handles simple tasks directly and delegates parallel work",
                    WorkModePickerAction::ApplyArgs(vec![
                        "set".into(),
                        "direct".into(),
                        "adaptive".into(),
                    ]),
                    cfg.direct == WorkDirect::Adaptive,
                    true,
                ),
                work_mode_entry(
                    "lead-only",
                    "direct",
                    "set direct lead-only",
                    "Keep direct edits on Lead unless explicitly delegated",
                    WorkModePickerAction::ApplyArgs(vec![
                        "set".into(),
                        "direct".into(),
                        "lead-only".into(),
                    ]),
                    cfg.direct == WorkDirect::LeadOnly,
                    false,
                ),
            ],
            WorkModeSettingTarget::DynamicSwitching => vec![
                work_mode_entry(
                    "on (true)",
                    "dynamic-switching",
                    "set dynamic-switching true",
                    "Allow Auto Mode to transition Single/Multi/Team at checkpoints",
                    WorkModePickerAction::ApplyArgs(vec![
                        "set".into(),
                        "dynamic-switching".into(),
                        "true".into(),
                    ]),
                    cfg.dynamic_switching,
                    true,
                ),
                work_mode_entry(
                    "off (false)",
                    "dynamic-switching",
                    "set dynamic-switching false",
                    "Keep initial mode selection unless emergency Worker failover requires Single",
                    WorkModePickerAction::ApplyArgs(vec![
                        "set".into(),
                        "dynamic-switching".into(),
                        "false".into(),
                    ]),
                    !cfg.dynamic_switching,
                    false,
                ),
            ],
            WorkModeSettingTarget::AllowEscalation => vec![
                work_mode_entry(
                    "off (false)",
                    "allow-escalation",
                    "set allow-escalation false",
                    "Keep workers inside the configured worker pool",
                    WorkModePickerAction::ApplyArgs(vec![
                        "set".into(),
                        "allow-escalation".into(),
                        "false".into(),
                    ]),
                    !cfg.allow_escalation,
                    false,
                ),
                work_mode_entry(
                    "on (true)",
                    "allow-escalation",
                    "set allow-escalation true",
                    "Allow fallback outside worker pool when all pool routes fail",
                    WorkModePickerAction::ApplyArgs(vec![
                        "set".into(),
                        "allow-escalation".into(),
                        "true".into(),
                    ]),
                    cfg.allow_escalation,
                    false,
                ),
            ],
            WorkModeSettingTarget::Lead
            | WorkModeSettingTarget::WorkerPool
            | WorkModeSettingTarget::FallbackLeads => unreachable!(),
        };
        entries.push(work_mode_entry(
            "← Back to /work-mode",
            "menu",
            "/work-mode",
            "Return to main work-mode settings",
            WorkModePickerAction::BackToMenu,
            false,
            false,
        ));

        let selected = entries
            .iter()
            .position(|entry| entry.is_current)
            .unwrap_or(0);
        self.inline_view_state = None;
        self.inline_interactive_state = Some(InlineInteractiveState {
            kind: PickerKind::Model,
            filtered: (0..entries.len()).collect(),
            entries,
            selected,
            column: 0,
            filter: String::new(),
            preview: false,
        });
    }

    fn open_work_mode_route_picker(&mut self, target: WorkModeSettingTarget) {
        let cfg = crate::config::Config::load().agents.work_mode;
        self.open_model_picker();
        let load_started = std::time::Instant::now();
        while self.pending_model_picker_load.is_some()
            && load_started.elapsed() < std::time::Duration::from_secs(2)
        {
            if self.poll_model_picker_load() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }

        let existing_entries = self
            .inline_interactive_state
            .as_mut()
            .map(|picker| {
                super::effort_picker::expand_antigravity_assignments(std::mem::take(
                    &mut picker.entries,
                ))
            })
            .unwrap_or_default();

        let mut entries = Vec::with_capacity(existing_entries.len() + 2);
        for mut entry in existing_entries {
            entry.options.retain(|option| {
                option.available
                    && !matches!(option.api_method.as_str(), "remote-catalog" | "current")
            });
            if entry.options.is_empty() {
                continue;
            }
            let selectors: Vec<String> = entry
                .options
                .iter()
                .map(|option| {
                    let selection = picker_route_selection(&entry, option);
                    format!("{}::{}", selection.api_method, selection.routed_model_spec())
                })
                .collect();
            let mut matched_option = None;
            for (opt_idx, (option, selector)) in
                entry.options.iter_mut().zip(selectors).enumerate()
            {
                let is_selected = match target {
                    WorkModeSettingTarget::Lead => cfg.lead.as_deref() == Some(selector.as_str()),
                    WorkModeSettingTarget::WorkerPool => {
                        cfg.worker_pool.iter().any(|item| item == &selector)
                    }
                    WorkModeSettingTarget::FallbackLeads => {
                        cfg.fallback_leads.iter().any(|item| item == &selector)
                    }
                    _ => false,
                };
                if is_selected && matched_option.is_none() {
                    matched_option = Some(opt_idx);
                }
                option.detail = match target {
                    WorkModeSettingTarget::Lead => {
                        if is_selected {
                            format!("[current lead] {}", selector)
                        } else {
                            selector
                        }
                    }
                    WorkModeSettingTarget::WorkerPool => {
                        if is_selected {
                            format!("[in worker pool · Enter removes] {}", selector)
                        } else {
                            format!("[Enter adds to pool] {}", selector)
                        }
                    }
                    WorkModeSettingTarget::FallbackLeads => {
                        if is_selected {
                            format!("[in fallback leads · Enter removes] {}", selector)
                        } else {
                            format!("[Enter adds fallback] {}", selector)
                        }
                    }
                    _ => selector,
                };
            }
            entry.selected_option = matched_option.unwrap_or(0);
            entry.is_current = matched_option.is_some();
            entry.is_default = false;
            entry.action = PickerAction::WorkMode(WorkModePickerAction::PickModelRoute(target));
            entries.push(entry);
        }

        let (clear_name, clear_detail, clear_current) = match target {
            WorkModeSettingTarget::Lead => (
                "use current session model",
                "Follow whichever model is active in the session (set lead current)",
                cfg.lead.is_none(),
            ),
            WorkModeSettingTarget::WorkerPool => (
                "clear worker pool (automatic)",
                "Let Lead pick from all healthy authorized models automatically",
                cfg.worker_pool.is_empty(),
            ),
            WorkModeSettingTarget::FallbackLeads => (
                "clear fallback leads (none)",
                "Remove all configured backup Lead routes",
                cfg.fallback_leads.is_empty(),
            ),
            _ => unreachable!(),
        };
        entries.insert(
            0,
            PickerEntry {
                name: clear_name.to_string(),
                options: vec![PickerOption {
                    provider: "default".to_string(),
                    api_method: match target {
                        WorkModeSettingTarget::Lead => "set lead current",
                        WorkModeSettingTarget::WorkerPool => "set worker-pool clear",
                        WorkModeSettingTarget::FallbackLeads => "set fallback-leads clear",
                        _ => "",
                    }
                    .to_string(),
                    available: true,
                    detail: clear_detail.to_string(),
                    estimated_reference_cost_micros: None,
                }],
                action: PickerAction::WorkMode(WorkModePickerAction::ClearRoute(target)),
                selected_option: 0,
                is_current: clear_current,
                is_default: false,
                is_favorite: false,
                recommended: false,
                recommendation_rank: usize::MAX,
                usage_score: 0,
                old: false,
                created_date: None,
                effort: None,
            },
        );
        entries.insert(
            1,
            work_mode_entry(
                "← Back to /work-mode",
                "menu",
                "/work-mode",
                "Return to main work-mode settings",
                WorkModePickerAction::BackToMenu,
                false,
                false,
            ),
        );

        let selected = entries
            .iter()
            .position(|entry| entry.is_current)
            .unwrap_or(0);
        self.inline_view_state = None;
        self.inline_interactive_state = Some(InlineInteractiveState {
            kind: PickerKind::Model,
            filtered: (0..entries.len()).collect(),
            entries,
            selected,
            column: 0,
            filter: String::new(),
            preview: false,
        });
    }
}
