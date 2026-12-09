//! Local plugin registry management; filesystem and Git work run off the input thread.

#[cfg(test)]
#[path = "dialog_plugin_tests.rs"]
mod tests;
use super::*;
use crate::plugin::{PluginManager, PluginScope};
use crate::tui::plugin_command::PluginCommand;
use serde_json::Value;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;

#[derive(Default, Clone)]
struct Snapshot {
    installed: Vec<Value>,
    available: Vec<Value>,
    marketplaces: Vec<Value>,
    errors: Vec<String>,
    busy: bool,
    message: String,
}

pub(super) struct PluginState {
    directory: PathBuf,
    snapshot: Snapshot,
    pending: Option<mpsc::Receiver<Snapshot>>,
}

impl PluginState {
    pub(super) fn start(&mut self, args: Vec<String>) {
        if self.snapshot.busy {
            return;
        }
        self.snapshot.busy = true;
        self.snapshot.message = if args.is_empty() {
            "Loading plugins…".into()
        } else {
            format!("Running {}…", args.join(" "))
        };
        let directory = self.directory.clone();
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        if let Err(error) = std::thread::Builder::new()
            .name("jcode-plugin-registry".into())
            .spawn(move || {
                let mut next = Snapshot::default();
                let manager = std::fs::metadata(&directory)
                    .map_err(anyhow::Error::from)
                    .and_then(|metadata| {
                        anyhow::ensure!(metadata.is_dir(), "Plugin project is not a directory");
                        PluginManager::for_dir(&directory)
                    });
                match manager {
                    Err(error) => next.errors.push(format!("{error:#}")),
                    Ok(manager) => {
                        if !args.is_empty() {
                            match execute(&manager, &args, &directory) {
                                Ok(()) => {
                                    next.message = format!(
                                        "Completed {}. Plugin registry saved.",
                                        args.join(" ")
                                    )
                                }
                                Err(error) => next.errors.push(format!("{error:#}")),
                            }
                        }
                        next.installed =
                            collect(manager.list(), &mut next.errors, "Installed plugins");
                        next.available = collect(manager.discover(), &mut next.errors, "Discovery");
                        next.marketplaces = collect(
                            manager.list_marketplaces(),
                            &mut next.errors,
                            "Marketplaces",
                        );
                        match manager.dependency_diagnostics() {
                            Ok(errors) => next.errors.extend(errors),
                            Err(error) => next.errors.push(format!("Dependencies: {error:#}")),
                        }
                    }
                }
                // Closing the dialog does not cancel an already requested registry transaction.
                if tx.send(next).is_err() {
                    crate::logging::debug("Plugin dialog closed before registry result");
                }
            })
        {
            self.snapshot.busy = false;
            self.snapshot
                .errors
                .push(format!("Cannot start plugin worker: {error}"));
            self.pending = None;
        }
    }

    fn poll(&mut self) -> bool {
        let Some(rx) = &self.pending else {
            return false;
        };
        match rx.try_recv() {
            Ok(snapshot) => self.snapshot = snapshot,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.snapshot.busy = false;
                self.snapshot
                    .errors
                    .push("Plugin worker ended without a result".into());
            }
        }
        self.pending = None;
        true
    }
}

fn collect<T: serde::Serialize>(
    result: anyhow::Result<Vec<T>>,
    errors: &mut Vec<String>,
    label: &str,
) -> Vec<Value> {
    match result.and_then(|rows| {
        rows.into_iter()
            .map(|row| serde_json::to_value(row).map_err(Into::into))
            .collect()
    }) {
        Ok(rows) => rows,
        Err(error) => {
            errors.push(format!("{label}: {error:#}"));
            Vec::new()
        }
    }
}

fn execute(manager: &PluginManager, args: &[String], directory: &Path) -> anyhow::Result<()> {
    let operation = args.first().map(String::as_str).unwrap_or("");
    if operation == "marketplace" {
        let target = args.get(2).map(String::as_str).unwrap_or("");
        match args.get(1).map(String::as_str) {
            Some("list") => {}
            Some("add") => {
                let path = Path::new(target);
                let local = directory.join(path);
                let remote = ["https://", "ssh://", "git@"]
                    .into_iter()
                    .any(|prefix| target.starts_with(prefix));
                let explicit = path.is_absolute()
                    || matches!(
                        path.components().next(),
                        Some(Component::CurDir | Component::ParentDir)
                    );
                let target = if !remote && (explicit || local.exists()) {
                    local.to_str().ok_or_else(|| {
                        anyhow::anyhow!("Local marketplace path is not valid UTF-8")
                    })?
                } else {
                    target
                };
                manager.add_marketplace(target)?;
            }
            Some("remove") => manager.remove_marketplace(target)?,
            Some("update") => {
                manager.update_marketplace(target)?;
            }
            _ => anyhow::bail!("{}", crate::tui::plugin_command::USAGE),
        }
        return Ok(());
    }
    let target = args
        .get(1)
        .ok_or_else(|| anyhow::anyhow!("Missing plugin name"))?;
    let scope: PluginScope = args.get(3).map(String::as_str).unwrap_or("user").parse()?;
    match operation {
        "install" => {
            manager.install(target, scope)?;
        }
        "enable" => manager.enable(target, scope)?,
        "disable" => manager.disable(target, scope)?,
        "uninstall" => manager.uninstall(target, scope)?,
        "update" => {
            manager.update(target, scope)?;
        }
        _ => anyhow::bail!("{}", crate::tui::plugin_command::USAGE),
    }
    Ok(())
}

fn text<'a>(row: &'a Value, field: &str) -> &'a str {
    row[field].as_str().unwrap_or("")
}
fn plugin_spec(row: &Value) -> String {
    let name = text(row, "name");
    let marketplace = text(row, "marketplace");
    if marketplace.is_empty() {
        name.into()
    } else {
        format!("{name}@{marketplace}")
    }
}
fn item(label: impl Into<String>, action: Option<ItemAction>) -> Item {
    Item {
        group: None,
        icon: None,
        label: label.into(),
        meta: Vec::new(),
        action,
    }
}
fn operation(label: &str, args: Vec<String>, busy: bool, confirm: bool) -> Item {
    item(
        label,
        (!busy).then_some({
            if confirm {
                ItemAction::Open(Route::PluginConfirm(args))
            } else {
                ItemAction::Plugin(args)
            }
        }),
    )
}

impl Dialog {
    pub(crate) fn paste_plugin_source(&mut self, text: &str) -> bool {
        let Some(view) = self
            .stack
            .last_mut()
            .filter(|view| view.route == Route::PluginAddMarketplace)
        else {
            return false;
        };
        let source = text.trim_end_matches(['\r', '\n']);
        if source.chars().any(char::is_control) {
            self.status =
                Some("Paste a single marketplace source without control characters".into());
            return true;
        }
        view.filter.push_str(source);
        self.status = None;
        true
    }

    pub(super) fn handle_plugin_key(&mut self, code: KeyCode) -> bool {
        let Some(view) = self.stack.last() else {
            return false;
        };
        if let Route::Plugin(tab) = &view.route
            && matches!(code, KeyCode::Left | KeyCode::Right)
        {
            let tabs = ["discover", "installed", "marketplaces", "errors"];
            let index = tabs.iter().position(|key| key == tab).unwrap_or(0);
            let index = (index + if code == KeyCode::Left { 3 } else { 1 }) % 4;
            self.stack = vec![self.plugin_view(&Route::Plugin(tabs[index].into()))];
            return true;
        }
        if view.route == Route::PluginAddMarketplace && code == KeyCode::Enter {
            let source = view.filter.trim().to_string();
            if !source.is_empty() {
                self.run(Some(ItemAction::Plugin(vec![
                    "marketplace".into(),
                    "add".into(),
                    source,
                ])));
            }
            return true;
        }
        false
    }

    pub(crate) fn plugins(directory: PathBuf, command: PluginCommand) -> Self {
        let (tab, args) = match command {
            PluginCommand::Browse(tab) => (tab, Vec::new()),
            PluginCommand::Run(args) => (
                if args.first().is_some_and(|s| s == "marketplace") {
                    "marketplaces"
                } else {
                    "installed"
                }
                .into(),
                args,
            ),
        };
        let mut plugin = PluginState {
            directory,
            snapshot: Snapshot::default(),
            pending: None,
        };
        plugin.start(args);
        let mut dialog = Self {
            stack: Vec::new(),
            plugin: Some(plugin),
            status: None,
            tasks: None,
        };
        dialog.stack.push(dialog.plugin_view(&Route::Plugin(tab)));
        dialog
    }

    pub(crate) fn refresh_plugin(&mut self) -> bool {
        if self.plugin.as_mut().is_some_and(PluginState::poll) {
            self.rebuild();
            return true;
        }
        false
    }

    pub(super) fn run(&mut self, action: Option<ItemAction>) {
        match action {
            Some(ItemAction::Open(route)) => self.stack.push(self.build(&route)),
            Some(ItemAction::Back) => {
                self.stack.pop();
            }
            Some(ItemAction::Plugin(args)) => {
                if let Some(plugin) = &mut self.plugin {
                    if plugin.snapshot.busy {
                        self.status = Some("Plugin registry is busy; wait and retry.".into());
                        return;
                    }
                    self.status = None;
                    plugin.start(args);
                }
                self.stack.truncate(1);
                self.rebuild();
            }
            None => {}
        }
    }

    pub(super) fn plugin_view(&self, route: &Route) -> View {
        let mut view = View::new(route.clone(), "Plugins");
        let Some(plugin) = &self.plugin else {
            return view;
        };
        let state = &plugin.snapshot;
        let active = match route {
            Route::Plugin(tab) | Route::PluginDetail(tab, ..) => tab.as_str(),
            Route::PluginAddMarketplace => "marketplaces",
            _ => "",
        };
        view.subtitle = [
            ("discover", "Discover"),
            ("installed", "Installed"),
            ("marketplaces", "Marketplaces"),
            ("errors", "Errors"),
        ]
        .into_iter()
        .map(|(key, label)| {
            let label = if key == "errors" {
                format!("Errors ({})", state.errors.len())
            } else {
                label.into()
            };
            if active == key {
                format!("[{label}]")
            } else {
                label
            }
        })
        .collect::<Vec<_>>()
        .join(" · ");
        if !state.message.is_empty() {
            view.body.push(state.message.clone());
        }
        if !state.errors.is_empty() && !matches!(route, Route::Plugin(tab) if tab == "errors") {
            view.body.push(format!(
                "{} error(s). Open Errors for details.",
                state.errors.len()
            ));
        }
        if state.marketplaces.is_empty() && !state.busy {
            view.notes
                .push("Suggested official source: anthropics/claude-plugins-official".into());
        }
        match route {
            Route::PluginAddMarketplace => {
                view.title = "Add marketplace".into();
                view.searchable = true;
                view.body
                    .push("Enter a Git URL, owner/repository, or local marketplace path.".into());
            }
            Route::Plugin(tab) => {
                view.items
                    .push(operation("Refresh", Vec::new(), state.busy, false));
                if state.marketplaces.is_empty()
                    && matches!(tab.as_str(), "discover" | "marketplaces")
                {
                    view.items.push(operation(
                        "Add official marketplace",
                        vec![
                            "marketplace".into(),
                            "add".into(),
                            "anthropics/claude-plugins-official".into(),
                        ],
                        state.busy,
                        false,
                    ));
                    if tab == "discover" {
                        view.items.push(item(
                            "Add another marketplace…",
                            Some(ItemAction::Open(Route::PluginAddMarketplace)),
                        ));
                    }
                }
                view.searchable = true;
                match tab.as_str() {
                    "errors" => {
                        view.searchable = false;
                        view.body.extend(state.errors.iter().cloned());
                        if state.errors.is_empty() && !state.busy {
                            view.body.push("No plugin registry errors reported.".into());
                        }
                    }
                    "marketplaces" => {
                        view.items.push(item(
                            "Add marketplace",
                            Some(ItemAction::Open(Route::PluginAddMarketplace)),
                        ));
                        view.notes
                            .push("Add a source: /plugin marketplace add <source>".into());
                        for row in &state.marketplaces {
                            let name = text(row, "name");
                            view.items.push(item(
                                name,
                                Some(ItemAction::Open(Route::PluginDetail(
                                    "marketplaces".into(),
                                    name.into(),
                                    String::new(),
                                ))),
                            ));
                        }
                        if state.marketplaces.is_empty() && !state.busy {
                            view.body.push("No marketplaces configured.".into());
                        }
                    }
                    tab => {
                        let rows = if tab == "installed" {
                            &state.installed
                        } else {
                            &state.available
                        };
                        for row in rows {
                            let spec = plugin_spec(row);
                            let mut entry = item(
                                spec.clone(),
                                Some(ItemAction::Open(Route::PluginDetail(
                                    tab.into(),
                                    spec,
                                    text(row, "scope").into(),
                                ))),
                            );
                            entry.meta.push(text(row, "description").into());
                            if tab == "installed" {
                                entry.meta.push(text(row, "scope").into());
                                entry.meta.push(
                                    if row["enabled"].as_bool().unwrap_or(false) {
                                        "enabled"
                                    } else {
                                        "disabled"
                                    }
                                    .into(),
                                );
                            }
                            view.items.push(entry);
                        }
                        if rows.is_empty() && !state.busy {
                            view.body.push(
                                if tab == "installed" {
                                    "No installed plugins."
                                } else {
                                    "No plugins discovered. Add a marketplace first."
                                }
                                .into(),
                            );
                        }
                    }
                }
            }
            Route::PluginDetail(tab, spec, selected_scope) => {
                view.title = spec.clone();
                if tab == "marketplaces" {
                    view.items.push(operation(
                        "Update marketplace",
                        vec!["marketplace".into(), "update".into(), spec.clone()],
                        state.busy,
                        false,
                    ));
                    view.items.push(operation(
                        "Remove marketplace",
                        vec!["marketplace".into(), "remove".into(), spec.clone()],
                        state.busy,
                        true,
                    ));
                } else if tab == "discover" {
                    for scope in ["user", "project", "local"] {
                        view.items.push(operation(
                            &format!("Install ({scope})"),
                            vec![
                                "install".into(),
                                spec.clone(),
                                "--scope".into(),
                                scope.into(),
                            ],
                            state.busy,
                            false,
                        ));
                    }
                } else if let Some(row) = state
                    .installed
                    .iter()
                    .find(|row| plugin_spec(row) == *spec && text(row, "scope") == selected_scope)
                {
                    let scope = text(row, "scope");
                    let scope = if scope.is_empty() { "user" } else { scope };
                    view.info.push(("Scope".into(), scope.into()));
                    let toggle = if row["enabled"].as_bool().unwrap_or(false) {
                        "disable"
                    } else {
                        "enable"
                    };
                    for action in [toggle, "update", "uninstall"] {
                        view.items.push(operation(
                            action,
                            vec![action.into(), spec.clone(), "--scope".into(), scope.into()],
                            state.busy,
                            action == "uninstall",
                        ));
                    }
                }
            }
            Route::PluginConfirm(args) => {
                view.title = "Confirm plugin operation".into();
                view.body.push(args.join(" "));
                view.items.push(item("Cancel", Some(ItemAction::Back)));
                view.items
                    .push(operation("Confirm", args.clone(), state.busy, false));
                view.on_escape = Some(ItemAction::Back);
            }
            _ => {}
        }
        view
    }
}
