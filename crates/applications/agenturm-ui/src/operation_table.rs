//! Selectable, host-supplied operation summaries and their recorded evidence.
use super::pane_filter::{self, Filter, FilterKey};
use super::*;
use ratatui::widgets::{Cell, Row, Table, TableState};
use std::collections::{BTreeMap, BTreeSet};

pub type OperationTables = BTreeMap<ExtensionId, Vec<OperationRow>>;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct ConfiguredMcpServer {
    pub name: String,
    pub client: String,
    pub scope: String,
    pub enabled: Option<bool>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct McpInventory {
    pub servers: Vec<ConfiguredMcpServer>,
    pub partial: bool,
}

#[derive(Clone, Debug)]
pub struct OperationRow {
    pub time: String,
    pub server: Option<String>,
    pub tool: String,
    pub result: Option<String>,
    pub latency: Option<String>,
    /// Time-ordered tool/check/file facts for the ordinary view, without storage identities.
    pub activity: Vec<MetricRow>,
    /// Additional exact evidence for the explicitly opened technical view.
    pub evidence: Vec<MetricRow>,
    /// Source-scoped event and revision for the recorded MCP call, when present.
    pub mcp_event: Option<(String, String, u32)>,
    /// Provider-neutral operation identity. UI navigation uses this typed
    /// identity and never parses the display/evidence strings.
    pub identity: Option<OperationIdentity>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationIdentity {
    pub source_id: String,
    pub session_id: String,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
    pub operation_id: String,
}

/// Which permitted detail reader an Operations row may open. A trace/call
/// reference or exact operation identity is required; no row invents access.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperationRevealKind {
    Command,
    Mcp,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationRevealModel {
    pub kind: OperationRevealKind,
    pub identity: Option<OperationIdentity>,
    pub call_ref: Option<(String, String, u32)>,
    pub label: String,
}

fn usable_value(value: &str) -> bool {
    let trimmed = value.trim();
    !trimmed.is_empty() && !matches!(trimmed, "—" | "Unreported" | "Unknown" | "none")
}

impl OperationRow {
    fn retained_value(&self, labels: &[&str]) -> Option<String> {
        self.evidence
            .iter()
            .chain(&self.activity)
            .find(|row| {
                labels
                    .iter()
                    .any(|label| row.label.eq_ignore_ascii_case(label))
                    && usable_value(&row.value)
            })
            .map(|row| row.value.trim().to_owned())
    }

    /// Permitted command label supplied by the app for this exact group.
    /// Raw private arguments never belong in this field.
    pub fn permitted_command(&self) -> Option<String> {
        self.retained_value(&["Command", "Permitted command"])
    }

    /// Authorized target when the app retained one; absent stays absent.
    pub fn allowed_target(&self) -> Option<String> {
        self.retained_value(&["Target"])
    }

    /// Exit code only when a retained numeric code exists; never invented.
    pub fn exit_code(&self) -> Option<i32> {
        let raw = self.retained_value(&["Exit code", "Exit", "Exit status"])?;
        raw.strip_prefix("exit ")
            .unwrap_or(&raw)
            .trim()
            .parse::<i32>()
            .ok()
    }

    /// Retained duration: computed latency wins; an explicit retained
    /// duration field is used only when latency is absent.
    pub fn duration(&self) -> Option<String> {
        self.latency
            .as_deref()
            .filter(|value| usable_value(value))
            .map(str::to_owned)
            .or_else(|| self.retained_value(&["Duration"]))
    }

    /// Permitted output state supplied by the app (no payload text).
    pub fn output_summary(&self) -> Option<String> {
        self.retained_value(&["Output", "Permitted output"])
    }

    fn output_reveal_available(&self) -> bool {
        self.output_summary().is_some_and(|value| {
            let value = value.to_ascii_lowercase();
            value.contains("available") || value.contains("retained") || value.contains("reads")
        })
    }

    /// Conditional command/detail fields for Operations detail. Server,
    /// latency, duration, exit and output appear only when retained; absent
    /// values are omitted rather than shown as `—` or `Unreported`.
    pub fn conditional_detail_fields(&self) -> Vec<(&'static str, String)> {
        let mut fields = Vec::new();
        if let Some(command) = self.permitted_command() {
            fields.push(("Command", command));
        }
        if let Some(target) = self.allowed_target() {
            fields.push(("Target", target));
        }
        if let Some(duration) = self.duration() {
            fields.push(("Duration", duration));
        }
        if let Some(code) = self.exit_code() {
            fields.push(("Exit code", code.to_string()));
        }
        if let Some(output) = self.output_summary() {
            fields.push(("Output", output));
        }
        fields
    }

    /// Permitted detail reader target. MCP requires the exact recorded call
    /// reference; Commands require an exact operation identity plus retained
    /// output availability. Anything else offers no reveal action.
    pub fn reveal_model(&self) -> Option<OperationRevealModel> {
        if let Some(call_ref) = &self.mcp_event {
            return Some(OperationRevealModel {
                kind: OperationRevealKind::Mcp,
                identity: self.identity.clone(),
                call_ref: Some(call_ref.clone()),
                label: self.tool.clone(),
            });
        }
        if self.tool == "Shell command" && self.output_reveal_available() {
            return self.identity.clone().map(|identity| OperationRevealModel {
                kind: OperationRevealKind::Command,
                identity: Some(identity),
                call_ref: None,
                label: self.tool.clone(),
            });
        }
        None
    }
}

/// Exact operation target reported by a trace span.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TraceOperationTarget {
    pub trace_id: String,
    pub span_id: String,
    pub source_id: String,
    pub session_id: String,
    pub worker_id: Option<String>,
    pub turn_id: Option<String>,
    pub operation_id: String,
}

/// Exact session scope for one MCP calls view. `worker_id == None` means the
/// main agent only, never every worker.
#[allow(dead_code)]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpScope {
    pub source_id: String,
    pub session_id: String,
    pub worker_id: Option<String>,
}

/// One recorded MCP call shown inside a server/operation group. Result and
/// latency belong to that call; `call_ref` is the exact retained event link
/// required before a trace jump is offered.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpCallEntry {
    pub time: String,
    pub server: Option<String>,
    pub operation: String,
    pub result: Option<String>,
    pub latency: Option<String>,
    pub identity: Option<OperationIdentity>,
    pub call_ref: Option<(String, String, u32)>,
}

#[allow(dead_code)]
impl McpCallEntry {
    /// Trace jump requires an exact recorded call link; a display label or a
    /// shared operation id alone is never enough.
    pub fn exact_call_link(&self) -> Option<&(String, String, u32)> {
        self.call_ref.as_ref()
    }
}

/// Calls grouped by server and operation, newest first inside each group.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpCallGroup {
    pub server: Option<String>,
    pub operation: String,
    pub calls: Vec<McpCallEntry>,
}

/// Observed or declared server summary. Counts are absent when no call was
/// loaded (or no error occurred), so the UI never prints an empty zero.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct McpServerSummary {
    pub server: Option<String>,
    pub records: Option<usize>,
    pub errors: Option<usize>,
    pub origin: Vec<String>,
}

/// Display model for MCP calls. Calls, server inventory and search are
/// separate collections; foreign sessions are excluded by exact scope.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct McpCalls {
    groups: Vec<McpCallGroup>,
    inventory: Vec<McpServerSummary>,
    partial: bool,
}

#[allow(dead_code)]
impl McpCalls {
    pub fn new(
        rows: &[OperationRow],
        configured: Option<&McpInventory>,
        scope: Option<&McpScope>,
    ) -> Self {
        let scoped: Vec<&OperationRow> = rows
            .iter()
            .filter(|row| match scope {
                None => true,
                Some(scope) => row.identity.as_ref().is_some_and(|identity| {
                    identity.source_id == scope.source_id
                        && identity.session_id == scope.session_id
                        && identity.worker_id == scope.worker_id
                }),
            })
            .collect();
        let mut group_index: BTreeMap<(Option<String>, String), usize> = BTreeMap::new();
        let mut groups: Vec<McpCallGroup> = Vec::new();
        for row in &scoped {
            let server = row.server.clone();
            let operation = row.tool.clone();
            let call = McpCallEntry {
                time: row.time.clone(),
                server: server.clone(),
                operation: operation.clone(),
                result: row.result.clone(),
                latency: row.latency.clone(),
                identity: row.identity.clone(),
                call_ref: row.mcp_event.clone(),
            };
            let key = (server.clone(), operation.clone());
            match group_index.get(&key) {
                Some(&index) => groups[index].calls.push(call),
                None => {
                    let index = groups.len();
                    group_index.insert(key, index);
                    groups.push(McpCallGroup {
                        server,
                        operation,
                        calls: vec![call],
                    });
                }
            }
        }
        groups.sort_by(|left, right| {
            left.server
                .as_deref()
                .unwrap_or("")
                .to_lowercase()
                .cmp(&right.server.as_deref().unwrap_or("").to_lowercase())
                .then_with(|| {
                    left.operation
                        .to_lowercase()
                        .cmp(&right.operation.to_lowercase())
                })
                .then_with(|| left.server.cmp(&right.server))
                .then_with(|| left.operation.cmp(&right.operation))
        });
        let mut observed: BTreeMap<Option<String>, (usize, usize)> = BTreeMap::new();
        for row in &scoped {
            let (count, errors) = observed.entry(row.server.clone()).or_default();
            *count += 1;
            *errors += usize::from(matches!(row.result.as_deref(), Some("failed" | "error")));
        }
        let mut declared: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for declaration in configured
            .into_iter()
            .flat_map(|inventory| &inventory.servers)
        {
            declared
                .entry(declaration.name.clone())
                .or_default()
                .insert(format!("{} · {}", declaration.client, declaration.scope));
        }
        let names: BTreeSet<Option<String>> = declared
            .keys()
            .cloned()
            .map(Some)
            .chain(observed.keys().cloned())
            .collect();
        let inventory = names
            .into_iter()
            .map(|server| {
                let counts = observed.get(&server).copied();
                let origin = server
                    .as_deref()
                    .and_then(|name| declared.get(name))
                    .map(|origins| origins.iter().cloned().collect::<Vec<_>>())
                    .unwrap_or_else(|| {
                        if server.is_some() {
                            vec!["Recorded on this page".into()]
                        } else {
                            Vec::new()
                        }
                    });
                McpServerSummary {
                    server,
                    records: counts
                        .map(|(records, _)| records)
                        .filter(|count| *count > 0),
                    errors: counts.map(|(_, errors)| errors).filter(|count| *count > 0),
                    origin,
                }
            })
            .collect();
        Self {
            groups,
            inventory,
            partial: configured.is_some_and(|inventory| inventory.partial),
        }
    }

    pub fn groups(&self) -> &[McpCallGroup] {
        &self.groups
    }

    pub fn calls(&self) -> impl Iterator<Item = &McpCallEntry> {
        self.groups.iter().flat_map(|group| group.calls.iter())
    }

    /// Inventory is a separate collection, never embedded above calls.
    pub fn inventory(&self) -> &[McpServerSummary] {
        &self.inventory
    }

    #[allow(dead_code)]
    pub fn partial(&self) -> bool {
        self.partial
    }

    /// Search matches call fields only (server, operation, result, latency,
    /// time); inventory origins are not call content.
    pub fn search(&self, query: &str) -> Vec<&McpCallEntry> {
        let words: Vec<String> = query
            .split_whitespace()
            .map(|word| word.to_lowercase())
            .collect();
        if words.is_empty() {
            return self.calls().collect();
        }
        self.calls()
            .filter(|call| {
                let text = format!(
                    "{} {} {} {} {}",
                    call.server.as_deref().unwrap_or(""),
                    call.operation,
                    call.result.as_deref().unwrap_or(""),
                    call.latency.as_deref().unwrap_or(""),
                    call.time
                )
                .to_lowercase();
                words.iter().all(|word| text.contains(word))
            })
            .collect()
    }
}

pub(super) struct Browser {
    panes: BTreeMap<ExtensionId, OperationList>,
}

#[derive(Default)]
pub(super) struct OperationList {
    rows: Vec<OperationRow>,
    selection: TableState,
    servers: Vec<String>,
    server_filter: Option<String>,
    visible: Vec<usize>,
    search: Filter,
    retained_search: bool,
    expanded: bool,
    references: bool,
    offset: u16,
    max_offset: u16,
    inventory: Option<ServerInventory>,
    inventory_open: bool,
    mcp: bool,
}

pub(super) enum SearchInput {
    Unhandled,
    Handled,
    Submit(String),
}

impl Browser {
    pub(super) fn new(tables: OperationTables, inventory: Option<McpInventory>) -> Self {
        Self {
            panes: tables
                .into_iter()
                .map(|(id, mut rows)| {
                    rows.reverse();
                    let selection =
                        TableState::default().with_selected((!rows.is_empty()).then_some(0));
                    // A session MCP view with zero recorded calls stays an
                    // empty call list: it never borrows configured global
                    // server scopes from another context.
                    let mcp_view = matches!(
                        id.as_str(),
                        "app.workspace-mcp" | "app.turn-mcp" | "app.session-mcp"
                    );
                    let show_inventory = match id.as_str() {
                        "app.workspace-mcp" | "app.turn-mcp" => true,
                        "app.session-mcp" => !rows.is_empty(),
                        _ => false,
                    };
                    let inventory =
                        show_inventory.then(|| ServerInventory::new(&rows, inventory.as_ref()));
                    let inventory_open = false;
                    if inventory.is_some() {
                        // Group calls by server and operation while keeping the
                        // newest call first inside each group. Inventory is
                        // never auto-shown above the call list.
                        rows.sort_by(|left, right| {
                            let key = |row: &OperationRow| {
                                (
                                    row.server.as_deref().unwrap_or("").to_lowercase(),
                                    row.tool.to_lowercase(),
                                    row.server.clone().unwrap_or_default(),
                                    row.tool.clone(),
                                )
                            };
                            key(left).cmp(&key(right))
                        });
                    }
                    (
                        id,
                        OperationList {
                            servers: rows
                                .iter()
                                .filter_map(|r| r.server.clone())
                                .collect::<BTreeSet<_>>()
                                .into_iter()
                                .collect(),
                            visible: (0..rows.len()).collect(),
                            rows,
                            selection,
                            inventory,
                            inventory_open,
                            mcp: mcp_view,
                            ..Default::default()
                        },
                    )
                })
                .collect(),
        }
    }

    pub(super) fn inherit_filters(&mut self, previous: &Self) {
        for (id, pane) in &mut self.panes {
            let Some(prior) = previous.panes.get(id) else {
                continue;
            };
            let selected = prior.selected_row().cloned();
            if pane.is_mcp() {
                pane.retained_search = prior.retained_search;
                if pane.retained_search {
                    pane.inventory_open = false;
                }
                pane.server_filter.clone_from(&prior.server_filter);
                pane.set_filter(prior.filter());
            } else {
                // A page-local filter stays applied when an older or newer
                // Operations/Activity page replaces the loaded rows.
                pane.set_filter(prior.filter());
            }
            if let Some(selected) = selected
                && let Some(position) = pane.visible.iter().position(|&index| {
                    let row = &pane.rows[index];
                    row.time == selected.time
                        && row.server == selected.server
                        && row.tool == selected.tool
                        && row.result == selected.result
                        && row.identity == selected.identity
                        && row.mcp_event == selected.mcp_event
                })
            {
                pane.selection.select(Some(position));
                pane.offset = 0;
            }
        }
    }

    pub(super) fn show_retained_search(&mut self, query: &str) {
        for pane in self.panes.values_mut().filter(|pane| pane.is_mcp()) {
            pane.retained_search = true;
            pane.inventory_open = false;
            pane.set_filter(Filter::with_query(query.to_owned()));
        }
    }

    pub(super) fn inherit_server_filters(&mut self, previous: &Self) {
        for (id, pane) in &mut self.panes {
            if let Some(prior) = previous.panes.get(id)
                && pane.is_mcp()
            {
                pane.server_filter.clone_from(&prior.server_filter);
                pane.apply_filters();
            }
        }
    }

    pub(super) fn active(&mut self, ui: &UiModel) -> Option<&mut OperationList> {
        self.panes.get_mut(ui.panes.get(ui.selected)?.id.as_ref()?)
    }

    pub(super) fn active_ref(&self, ui: &UiModel) -> Option<&OperationList> {
        self.panes.get(ui.panes.get(ui.selected)?.id.as_ref()?)
    }

    pub(super) fn select_trace_target(
        &mut self,
        ui: &UiModel,
        target: &TraceOperationTarget,
    ) -> Result<(), &'static str> {
        let pane = self
            .panes
            .get_mut(
                ui.panes
                    .get(ui.selected)
                    .and_then(|pane| pane.id.as_ref())
                    .ok_or("Operations pane is unavailable")?,
            )
            .ok_or("Operations pane is unavailable")?;
        let matches = pane
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                row.identity.as_ref().is_some_and(|identity| {
                    identity.source_id == target.source_id
                        && identity.session_id == target.session_id
                        && identity.operation_id == target.operation_id
                        && target
                            .worker_id
                            .as_ref()
                            .is_none_or(|worker| identity.worker_id.as_ref() == Some(worker))
                        && target
                            .turn_id
                            .as_ref()
                            .is_none_or(|turn| identity.turn_id.as_ref() == Some(turn))
                })
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        match matches.as_slice() {
            [] => Err("No exact recorded operation matches this trace span"),
            [index] => {
                let Some(visible_index) = pane.visible.iter().position(|visible| visible == index)
                else {
                    return Err("The matching operation is hidden by the current filter");
                };
                pane.selection.select(Some(visible_index));
                pane.expanded = false;
                pane.references = false;
                pane.offset = 0;
                Ok(())
            }
            _ => Err("This trace span matches multiple operations; refusing an ambiguous jump"),
        }
    }
}

impl OperationList {
    pub(super) fn is_mcp(&self) -> bool {
        self.mcp
    }

    pub(super) fn selected_row(&self) -> Option<&OperationRow> {
        if self.inventory_open {
            return None;
        }
        self.rows
            .get(*self.visible.get(self.selection.selected()?)?)
    }

    pub(super) fn expanded(&self) -> bool {
        self.expanded
    }

    pub(super) fn key_hint(&self) -> &'static str {
        let exact_call = self
            .selected_row()
            .is_some_and(|row| row.mcp_event.is_some());
        if let Some(keys) = self.search.keys() {
            keys
        } else if self.inventory_open {
            "↑↓ servers · i calls · Esc back · ←→ views"
        } else if self.expanded && self.inventory.is_some() && exact_call {
            "# references · t traces · m payload · Esc back"
        } else if self.expanded
            && self.selected_row().is_some_and(|row| {
                row.reveal_model()
                    .is_some_and(|reveal| reveal.kind == OperationRevealKind::Command)
            })
        {
            "C output · # references · ↑↓ scroll · Esc back"
        } else if self.expanded {
            "# references · ↑↓ scroll · Esc back"
        } else if self.rows.is_empty() && self.inventory.is_some() {
            "/ search · i servers · Esc back"
        } else if self.inventory.is_some() && exact_call {
            "/ search · f server · i inventory · Enter inspect · t trace"
        } else if self.inventory.is_some() {
            "/ search · f server · i inventory · Enter inspect"
        } else if self.search.active() {
            "↑↓ select · / edit filter · Esc clear · Enter inspect"
        } else {
            "/ filter · ↑↓ select / scroll · Enter inspect · Esc back · ←→ views"
        }
    }

    pub(super) fn search_key(&mut self, key: KeyCode) -> SearchInput {
        if self.expanded {
            return SearchInput::Unhandled;
        }
        if !self.is_mcp() {
            // Activity and Operations panes filter their loaded page locally.
            // Retained MCP searches stay server-side through Submit below.
            if key != KeyCode::Char('/') && !self.search.editing() {
                return SearchInput::Unhandled;
            }
            return match self.search.key(key) {
                FilterKey::Ignored => SearchInput::Unhandled,
                FilterKey::Handled => SearchInput::Handled,
                FilterKey::Changed => {
                    self.apply_filters();
                    SearchInput::Handled
                }
            };
        }
        if self.inventory_open {
            return SearchInput::Unhandled;
        }
        let previous = self.search.committed();
        match self.search.key(key) {
            FilterKey::Ignored => SearchInput::Unhandled,
            FilterKey::Handled => SearchInput::Handled,
            FilterKey::Changed => {
                let query = self.search.query().to_owned();
                self.search = previous;
                SearchInput::Submit(query)
            }
        }
    }

    pub(super) fn editing_filter(&self) -> bool {
        self.search.editing()
    }

    pub(super) fn filter(&self) -> Filter {
        self.search.committed()
    }

    pub(super) fn set_filter(&mut self, filter: Filter) {
        self.search = filter;
        self.apply_filters();
    }

    fn apply_filters(&mut self) {
        let previous = self
            .selection
            .selected()
            .and_then(|row| self.visible.get(row).copied());
        let server = self.server_filter.as_ref();
        self.visible = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| {
                let fields = std::iter::once(row.tool.as_str())
                    .chain(row.server.as_deref())
                    .chain(row.result.as_deref())
                    .chain(row.latency.as_deref())
                    .chain(
                        row.activity
                            .iter()
                            .chain(&row.evidence)
                            .map(|field| field.value.as_str()),
                    );
                (server.is_none_or(|server| row.server.as_ref() == Some(server))
                    && (self.retained_search || self.search.matches(fields)))
                .then_some(index)
            })
            .collect();
        self.selection =
            TableState::default().with_selected(pane_filter::selection(&self.visible, previous));
        self.offset = 0;
    }

    pub(super) fn key(&mut self, key: KeyCode) -> bool {
        if let Some(inventory) = &mut self.inventory {
            if !self.expanded
                && (key == KeyCode::Char('i') || self.inventory_open && key == KeyCode::Esc)
            {
                self.inventory_open = !self.inventory_open;
                return true;
            }
            if self.inventory_open {
                return inventory.key(key);
            }
        }
        if !self.expanded
            && self.search.active()
            && !self.search.editing()
            && !self.retained_search
            && key == KeyCode::Esc
        {
            self.search = Filter::default();
            self.apply_filters();
            return true;
        }
        if !self.expanded && self.is_mcp() && (!self.retained_search || self.search.editing()) {
            match self.search.key(key) {
                FilterKey::Changed => {
                    self.apply_filters();
                    return true;
                }
                FilterKey::Handled => return true,
                FilterKey::Ignored => {}
            }
        }
        if key == KeyCode::Char('f')
            && !self.expanded
            && self.is_mcp()
            && (!self.servers.is_empty() || self.server_filter.is_some())
        {
            let next = self.server_filter.as_ref().map_or(0, |current| {
                self.servers.partition_point(|server| server <= current)
            });
            self.server_filter = self.servers.get(next).cloned();
            self.apply_filters();
            return true;
        }
        let Some(i) = self.selection.selected() else {
            return false;
        };
        match key {
            KeyCode::Enter => self.expanded = true,
            KeyCode::Char('#') if self.expanded => {
                self.references = !self.references;
                self.offset = 0;
            }
            KeyCode::Esc if self.expanded => {
                self.expanded = false;
                self.references = false;
                self.offset = 0;
            }
            KeyCode::Down | KeyCode::Char('j') if self.expanded => {
                self.offset = self.offset.saturating_add(1).min(self.max_offset)
            }
            KeyCode::Up | KeyCode::Char('k') if self.expanded => {
                self.offset = self.offset.saturating_sub(1)
            }
            KeyCode::Down | KeyCode::Char('j') => self
                .selection
                .select(Some((i + 1).min(self.visible.len() - 1))),
            KeyCode::Up | KeyCode::Char('k') => self.selection.select(Some(i.saturating_sub(1))),
            _ => return false,
        }
        true
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, area: Rect, title: &str) {
        if self.inventory_open
            && let Some(inventory) = &mut self.inventory
        {
            inventory.draw(frame, area);
            return;
        }
        // Inventory is separate: it renders only when explicitly opened with
        // `i`. Calls views never embed an unrelated server sidebar above rows.
        let content = area;
        let content = if !self.expanded
            && let Some(field) = self.search.field(
                if self.is_mcp() {
                    "Search retained MCP:"
                } else {
                    "Filter page:"
                },
                content.width,
            ) {
            let [query, rest] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(content);
            frame.render_widget(Paragraph::new(field), query);
            rest
        } else {
            content
        };
        let (list, detail) = if self.expanded {
            (Rect::default(), content)
        } else if content.width >= 96 && !self.visible.is_empty() {
            let [left, right] =
                crate::components::columns(frame, content, Constraint::Percentage(58));
            (left, right)
        } else {
            (content, Rect::default())
        };
        if !list.is_empty() {
            let filter =
                if !self.is_mcp() || (self.servers.is_empty() && self.server_filter.is_none()) {
                    String::new()
                } else {
                    let server = self.server_filter.as_deref().unwrap_or("All servers");
                    format!(" · f {}", visible_text(server))
                };
            let block = panel(format!(
                " {title} · {} on page{}{} ",
                self.visible.len(),
                if self.inventory.is_some() {
                    " · i servers"
                } else {
                    ""
                },
                filter,
            ));
            if self.visible.is_empty() {
                let empty = if self.retained_search {
                    "No matching retained calls on this page"
                } else if self.rows.is_empty() && self.is_mcp() {
                    "No MCP calls recorded on this page."
                } else if self.rows.is_empty() {
                    "No recorded operations on this page"
                } else if self.is_mcp() {
                    "No matching MCP calls on this page · Esc clears filter"
                } else {
                    "No matching operations on this page · Esc clears filter"
                };
                frame.render_widget(Paragraph::new(empty).block(block), list);
            } else {
                let compact = list.width < 70 || !self.is_mcp();
                let show_server = !compact
                    && self
                        .visible
                        .iter()
                        .any(|&index| self.rows[index].server.is_some());
                let show_latency = !compact
                    && self
                        .visible
                        .iter()
                        .any(|&index| self.rows[index].latency.is_some());
                let mut headings = vec!["UTC"];
                if show_server {
                    headings.push("Server");
                }
                headings.extend(["Tool / method", "Result"]);
                if show_latency {
                    headings.push("Latency");
                }
                let header = Row::new(headings).style(heading_style());
                let rows = self.visible.iter().enumerate().map(|(position, &index)| {
                    let op = &self.rows[index];
                    let mut cells = Vec::new();
                    let time = op
                        .time
                        .split_once(' ')
                        .map_or(op.time.as_str(), |(_, time)| time.trim_end_matches('Z'));
                    cells.push(Cell::from(visible_text(time)).style(theme::muted()));
                    if show_server {
                        cells.push(Cell::from(visible_text(op.server.as_deref().unwrap_or(""))));
                    }
                    cells.push(Cell::from(visible_text(&op.tool)));
                    cells.push(
                        Cell::from(visible_text(op.result.as_deref().unwrap_or("Unknown")))
                            .style(theme::status(op.result.as_deref().unwrap_or(""))),
                    );
                    if show_latency {
                        cells.push(Cell::from(visible_text(
                            op.latency.as_deref().unwrap_or(""),
                        )));
                    }
                    Row::new(cells).style(theme::row(position))
                });
                let widths = if compact {
                    vec![
                        Constraint::Length(8),
                        Constraint::Fill(1),
                        Constraint::Length(10),
                    ]
                } else {
                    let mut widths = vec![Constraint::Length(8)];
                    if show_server {
                        widths.push(Constraint::Ratio(1, 5));
                    }
                    widths.push(Constraint::Fill(1));
                    widths.push(Constraint::Length(10));
                    if show_latency {
                        widths.push(Constraint::Length(10));
                    }
                    widths
                };
                frame.render_stateful_widget(
                    Table::new(rows, widths)
                        .header(header)
                        .block(block)
                        .row_highlight_style(selection_style())
                        .highlight_symbol("› "),
                    list,
                    &mut self.selection,
                );
            }
        }
        if detail.is_empty() {
            return;
        }
        let Some(row) = self.selected_row() else {
            return;
        };
        let block = panel(" Operation detail ");
        let inner = block.inner(detail);
        let mut lines = vec![Line::styled(visible_text(&row.tool), heading_style())];
        for (label, value) in [
            ("Result", Some(row.result.as_deref().unwrap_or("Unknown"))),
            ("Observed", Some(row.time.as_str())),
            ("Server", row.server.as_deref()),
        ] {
            let Some(value) = value else { continue };
            lines.push(Line::from(vec![
                Span::styled(format!("{label:<10}"), label_style()),
                Span::raw(visible_text(value)),
            ]));
        }
        if let Some(duration) = row.duration() {
            lines.push(Line::from(vec![
                Span::styled(format!("{:<10}", "Duration"), label_style()),
                Span::raw(visible_text(&duration)),
            ]));
        }
        for (label, value) in row.conditional_detail_fields() {
            if label == "Duration" {
                continue;
            }
            lines.push(Line::from(vec![
                Span::styled(format!("{label:<10}"), label_style()),
                Span::raw(visible_text(&value)),
            ]));
        }
        // Conditional fields only: absent server, latency, worker or exact
        // call link produce no placeholder rows or static warnings.
        if self.references {
            lines.push(Line::styled("Technical references", heading_style()));
            if let Some((source, event, revision)) = &row.mcp_event {
                lines.extend(
                    wrap_display_width(
                        &visible_text(&format!("{source} / {event} r{revision}")),
                        usize::from(inner.width.max(1)),
                    )
                    .into_iter()
                    .map(Line::from),
                );
            }
        } else if !row.activity.is_empty() {
            lines.push(Line::styled("Recorded activity", heading_style()));
        }
        for event in if self.references {
            &row.evidence
        } else {
            &row.activity
        } {
            lines.push(Line::styled(visible_text(&event.label), label_style()));
            lines.extend(
                wrap_display_width(&visible_text(&event.value), usize::from(inner.width.max(1)))
                    .into_iter()
                    .map(Line::from),
            );
        }
        self.max_offset = lines
            .len()
            .saturating_sub(inner.height.into())
            .min(u16::MAX.into()) as u16;
        self.offset = self.offset.min(self.max_offset);
        frame.render_widget(
            Paragraph::new(lines).block(block).scroll((self.offset, 0)),
            detail,
        );
    }
}

struct InventoryRow {
    name: Option<String>,
    declarations: Vec<ConfiguredMcpServer>,
    counts: Option<(usize, usize)>,
}

impl InventoryRow {
    fn name(&self) -> &str {
        self.name.as_deref().unwrap_or("Unreported")
    }

    fn provenance(&self) -> String {
        if self.name.is_none() {
            return "Server name not reported".into();
        }
        if self.declarations.is_empty() {
            return "Recorded on this page".into();
        }
        self.declarations
            .iter()
            .map(|server| format!("{} · {}", server.client, server.scope))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(" · ")
    }

    fn state(&self) -> &'static str {
        if self.name.is_none() {
            return "Name unreported";
        }
        let disabled = self
            .declarations
            .iter()
            .any(|server| server.enabled == Some(false));
        match (
            self.declarations.is_empty(),
            self.counts.is_some(),
            disabled,
        ) {
            (true, _, _) => "Observed",
            (false, true, false) => "Observed & config",
            (false, true, true) => "Observed, disabled",
            (false, false, true) => "Disabled config",
            (false, false, false) => "Configured · idle",
        }
    }
}

struct ServerInventory {
    rows: Vec<InventoryRow>,
    selection: TableState,
    partial: bool,
}

impl ServerInventory {
    fn new(calls: &[OperationRow], configured: Option<&McpInventory>) -> Self {
        let mut observed: BTreeMap<Option<&str>, (usize, usize)> = BTreeMap::new();
        for call in calls {
            let (count, errors) = observed.entry(call.server.as_deref()).or_default();
            *count += 1;
            *errors += usize::from(matches!(call.result.as_deref(), Some("failed" | "error")));
        }
        let mut declared: BTreeMap<&str, Vec<ConfiguredMcpServer>> = BTreeMap::new();
        for declaration in configured
            .into_iter()
            .flat_map(|inventory| &inventory.servers)
        {
            declared
                .entry(declaration.name.as_str())
                .or_default()
                .push(declaration.clone());
        }
        let names = declared
            .keys()
            .copied()
            .map(Some)
            .chain(observed.keys().copied())
            .collect::<BTreeSet<_>>();
        // One row per server, as in the reference: configuration and the calls
        // loaded on this page are joined by the exact recorded server name.
        let mut rows: Vec<_> = names
            .into_iter()
            .map(|name| InventoryRow {
                name: name.map(str::to_owned),
                declarations: name
                    .and_then(|name| declared.get(name))
                    .cloned()
                    .unwrap_or_default(),
                counts: observed.get(&name).copied(),
            })
            .collect();
        rows.sort_by(|left, right| {
            left.name()
                .to_lowercase()
                .cmp(&right.name().to_lowercase())
                .then_with(|| left.name().cmp(right.name()))
                .then_with(|| left.name.cmp(&right.name))
                .then_with(|| left.declarations.cmp(&right.declarations))
        });
        Self {
            selection: TableState::default().with_selected((!rows.is_empty()).then_some(0)),
            partial: configured.is_some_and(|inventory| inventory.partial),
            rows,
        }
    }

    fn key(&mut self, key: KeyCode) -> bool {
        let index = self.selection.selected().unwrap_or(0);
        let next = match key {
            KeyCode::Down | KeyCode::Char('j') => index.saturating_add(1),
            KeyCode::Up | KeyCode::Char('k') => index.saturating_sub(1),
            KeyCode::PageDown => index.saturating_add(5),
            KeyCode::PageUp => index.saturating_sub(5),
            KeyCode::Enter => return true,
            _ => return false,
        };
        if !self.rows.is_empty() {
            self.selection.select(Some(next.min(self.rows.len() - 1)));
        }
        true
    }

    fn draw(&mut self, frame: &mut Frame, area: Rect) {
        let [table, footer] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).areas(area);
        self.draw_table(frame, table, true);
        let compact = area.width < 96;
        let origin = if compact {
            self.selection
                .selected()
                .and_then(|index| self.rows.get(index))
                .map(|row| {
                    format!(
                        "{} · {}",
                        visible_text(row.name()),
                        visible_text(&row.provenance())
                    )
                })
                .unwrap_or_default()
        } else {
            // The origin column already shows provenance at wide sizes; never
            // repeat the same origin in a footer line.
            String::new()
        };
        let coverage = if self.partial {
            "Partial configuration · counts are loaded records"
        } else {
            "Counts are records · one invocation can have several"
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(origin, label_style()),
                Line::styled(coverage, theme::muted()),
            ]),
            footer,
        );
    }

    fn draw_table(&mut self, frame: &mut Frame, area: Rect, focused: bool) {
        let title = panel(" MCP servers · i records / inventory ");
        if self.rows.is_empty() {
            frame.render_widget(
                Paragraph::new("No server declarations or recorded calls on this page")
                    .block(title),
                area,
            );
            return;
        }
        let wide = area.width >= 96;
        let mut widths = vec![Constraint::Fill(1), Constraint::Length(18)];
        let mut headings = vec!["Server", "Evidence"];
        if wide {
            widths.push(Constraint::Length(24));
            headings.push("Origin");
        }
        widths.extend([Constraint::Length(7), Constraint::Length(13)]);
        headings.extend(["Records", "Error records"]);
        let rows = self.rows.iter().enumerate().map(|(index, row)| {
            let mut cells = vec![
                Cell::from(visible_text(row.name())),
                Cell::from(row.state()),
            ];
            if wide {
                cells.push(Cell::from(visible_text(&row.provenance())));
            }
            let counts = row.counts.map_or_else(
                || ("—".to_owned(), "—".to_owned()),
                |(calls, errors)| {
                    (
                        calls.to_string(),
                        if errors == 0 {
                            "—".to_owned()
                        } else {
                            errors.to_string()
                        },
                    )
                },
            );
            cells.push(Cell::from(Line::from(counts.0).right_aligned()));
            cells.push(Cell::from(Line::from(counts.1).right_aligned()));
            Row::new(cells).style(theme::row(index))
        });
        let table = Table::new(rows, widths)
            .header(Row::new(headings).style(heading_style()))
            .block(title)
            .row_highlight_style(selection_style())
            .highlight_symbol("› ");
        if focused {
            frame.render_stateful_widget(table, area, &mut self.selection);
        } else {
            frame.render_widget(table, area);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn operation(identity: OperationIdentity) -> OperationRow {
        OperationRow {
            time: "2026-11-26 00:00:00Z".into(),
            server: None,
            tool: identity.operation_id.clone(),
            result: None,
            latency: None,
            activity: vec![],
            evidence: Vec::new(),
            mcp_event: None,
            identity: Some(identity),
        }
    }

    fn operation_context(id: ExtensionId) -> UiModel {
        let mut ui = UiModel::default();
        ui.panes.push(Pane {
            id: Some(id),
            title: "Operations".into(),
            rows: Vec::new(),
        });
        ui
    }

    fn identity(
        operation_id: &str,
        worker_id: Option<&str>,
        turn_id: Option<&str>,
    ) -> OperationIdentity {
        OperationIdentity {
            source_id: "harness.codex".into(),
            session_id: "session-1".into(),
            worker_id: worker_id.map(str::to_owned),
            turn_id: turn_id.map(str::to_owned),
            operation_id: operation_id.into(),
        }
    }

    #[test]
    fn trace_target_selects_only_the_exact_typed_operation_and_scope() {
        let id = ExtensionId::parse("test.operations").unwrap();
        let rows = vec![
            operation(identity("same-op", Some("worker-a"), Some("turn-a"))),
            operation(identity("same-op", Some("worker-b"), Some("turn-b"))),
            operation(OperationIdentity {
                source_id: "harness.pi".into(),
                session_id: "session-1".into(),
                worker_id: Some("worker-a".into()),
                turn_id: Some("turn-a".into()),
                operation_id: "same-op".into(),
            }),
        ];
        let mut browser = Browser::new([(id.clone(), rows)].into(), None);
        let ui = operation_context(id);
        let target = TraceOperationTarget {
            trace_id: "trace-1".into(),
            span_id: "span-1".into(),
            source_id: "harness.codex".into(),
            session_id: "session-1".into(),
            worker_id: Some("worker-b".into()),
            turn_id: Some("turn-b".into()),
            operation_id: "same-op".into(),
        };

        browser.select_trace_target(&ui, &target).unwrap();
        let selected = browser.active_ref(&ui).unwrap().selected_row().unwrap();
        assert_eq!(
            selected.identity.as_ref().unwrap().worker_id.as_deref(),
            Some("worker-b")
        );
        assert_eq!(
            selected.identity.as_ref().unwrap().turn_id.as_deref(),
            Some("turn-b")
        );
    }

    #[test]
    fn trace_target_fails_closed_for_zero_ambiguous_or_filter_hidden_matches() {
        let id = ExtensionId::parse("test.operations").unwrap();
        let matching = identity("same-op", Some("worker-a"), Some("turn-a"));
        let rows = vec![operation(matching.clone()), operation(matching)];
        let mut browser = Browser::new([(id.clone(), rows)].into(), None);
        let ui = operation_context(id);
        let target = TraceOperationTarget {
            trace_id: "trace-1".into(),
            span_id: "span-1".into(),
            source_id: "harness.codex".into(),
            session_id: "session-1".into(),
            worker_id: Some("worker-a".into()),
            turn_id: Some("turn-a".into()),
            operation_id: "same-op".into(),
        };
        let absent = TraceOperationTarget {
            operation_id: "missing-op".into(),
            ..target.clone()
        };
        assert_eq!(
            browser.select_trace_target(&ui, &absent),
            Err("No exact recorded operation matches this trace span")
        );
        assert_eq!(
            browser.select_trace_target(&ui, &target),
            Err("This trace span matches multiple operations; refusing an ambiguous jump")
        );

        let id = ExtensionId::parse("test.operations").unwrap();
        let rows = vec![
            operation(identity("other-op", Some("worker-a"), Some("turn-a"))),
            operation(identity("same-op", Some("worker-a"), Some("turn-a"))),
        ];
        let mut browser = Browser::new([(id.clone(), rows)].into(), None);
        let ui = operation_context(id.clone());
        let pane = browser.panes.get_mut(&id).unwrap();
        let hidden = pane
            .rows
            .iter()
            .position(|row| {
                row.identity
                    .as_ref()
                    .is_some_and(|identity| identity.operation_id == "same-op")
            })
            .unwrap();
        pane.visible.retain(|index| *index != hidden);
        assert_eq!(
            browser.select_trace_target(&ui, &target),
            Err("The matching operation is hidden by the current filter")
        );
    }

    #[test]
    fn filter_expand_and_return_keep_the_selected_occurrence() {
        let id = ExtensionId::parse("app.workspace-mcp").unwrap();
        let rows = ["a", "b", "a"]
            .into_iter()
            .enumerate()
            .map(|(i, server)| OperationRow {
                time: format!("2026-11-23 00:00:0{i}Z"),
                server: Some(server.into()),
                tool: format!("tool-{i}"),
                result: Some("succeeded".into()),
                latency: None,
                activity: vec![],
                evidence: vec![],
                mcp_event: Some(("source".into(), format!("event-{i}"), 0)),
                identity: None,
            })
            .collect();
        let mut browser = Browser::new([(id.clone(), rows)].into(), None);
        let list = browser.panes.get_mut(&id).unwrap();
        assert!(list.key(KeyCode::Char('f')));
        assert_eq!(list.visible.len(), 2);
        assert_eq!(list.selected_row().unwrap().tool, "tool-0");
        assert!(list.key(KeyCode::Down));
        let selected = list.selected_row().unwrap().tool.clone();
        assert!(list.key(KeyCode::Enter));
        assert!(list.key(KeyCode::Down));
        assert!(list.key(KeyCode::Esc));
        assert_eq!(list.selected_row().unwrap().tool, selected);
        assert!(list.key(KeyCode::Char('f')));
        assert_eq!(list.visible.len(), 1);
        assert_eq!(list.selected_row().unwrap().tool, "tool-1");
        assert!(list.key(KeyCode::Char('f')));
        assert_eq!(list.visible.len(), 3);
    }

    #[test]
    fn operation_identity_is_opt_in_and_resets_on_return() {
        let pane = ExtensionId::parse("app.workspace-mcp").unwrap();
        let key = "7bbdcf41-b1a6-47c0-ad1e-c12cb81ea903";
        let calls = vec![OperationRow {
            time: "2026-11-29 12:34:56Z".into(),
            server: Some("docs".into()),
            tool: "search".into(),
            result: Some("failed".into()),
            latency: None,
            activity: vec![MetricRow {
                label: "MCP call".into(),
                value: "tools/call · failed".into(),
            }],
            evidence: vec![MetricRow {
                label: "Session".into(),
                value: key.into(),
            }],
            mcp_event: Some(("fixture.source".into(), "exact-event".into(), 1)),
            identity: None,
        }];
        let mut browser = Browser::new([(pane.clone(), calls)].into(), None);
        let list = browser.panes.get_mut(&pane).unwrap();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 36)).unwrap();
        let mut draw = |list: &mut OperationList| {
            terminal.draw(|f| list.draw(f, f.area(), "MCP")).unwrap();
            terminal.backend().to_string()
        };
        for expanded in [false, true] {
            if expanded {
                assert!(list.key(KeyCode::Enter));
            }
            let text = draw(list);
            for fact in ["search", "12:34:56", "failed", "tools/call"] {
                assert!(text.contains(fact), "{text}");
            }
            for removed in [
                "Call arguments not shown",
                "Exact tool and target not shown",
                "Recorded worker",
            ] {
                assert!(!text.contains(removed), "static warning remained: {text}");
            }
            assert!(!text.contains(key) && !text.contains("exact-event"));
        }
        assert!(list.key(KeyCode::Char('#')));
        assert!(draw(list).contains(key));
        assert!(list.key(KeyCode::Esc));
        assert!(list.key(KeyCode::Enter));
        assert!(!draw(list).contains(key));
    }

    #[test]
    fn operations_filter_the_loaded_page_and_clear_with_escape() {
        let id = ExtensionId::parse("test.operations").unwrap();
        let rows = [
            ("tool-shell", Some("main"), Some("failed")),
            ("tool-read", Some("worker-a"), Some("succeeded")),
            ("tool-check", None, None),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (tool, server, result))| OperationRow {
            time: format!("2026-11-23 00:00:0{i}Z"),
            server: server.map(str::to_owned),
            tool: tool.into(),
            result: result.map(str::to_owned),
            latency: None,
            activity: vec![],
            evidence: vec![MetricRow {
                label: "Worker".into(),
                value: if i == 1 { "worker-a" } else { "" }.into(),
            }],
            mcp_event: None,
            identity: None,
        })
        .collect();
        let mut browser = Browser::new([(id.clone(), rows)].into(), None);
        let list = browser.panes.get_mut(&id).unwrap();
        assert!(!list.is_mcp());
        let search = |list: &mut OperationList, text: &str| {
            assert!(matches!(
                list.search_key(KeyCode::Char('/')),
                SearchInput::Handled
            ));
            for ch in text.chars() {
                assert!(matches!(
                    list.search_key(KeyCode::Char(ch)),
                    SearchInput::Handled
                ));
            }
        };
        search(list, "worker-a failed");
        // Every word must match somewhere in the row's recorded fields.
        assert!(matches!(
            list.search_key(KeyCode::Enter),
            SearchInput::Handled
        ));
        assert!(list.visible.is_empty());
        assert!(list.key(KeyCode::Esc));
        assert_eq!(list.visible.len(), 3);
        search(list, "worker-a");
        assert!(matches!(
            list.search_key(KeyCode::Enter),
            SearchInput::Handled
        ));
        assert_eq!(
            list.selected_row().map(|row| row.tool.as_str()),
            Some("tool-read")
        );
        let row = list.selected_row().unwrap();
        assert_eq!(
            row.evidence
                .iter()
                .find(|field| field.label == "Worker")
                .map(|field| field.value.as_str()),
            Some("worker-a")
        );
        assert!(list.key(KeyCode::Esc));
        search(list, "tool-check");
        assert!(matches!(
            list.search_key(KeyCode::Enter),
            SearchInput::Handled
        ));
        assert!(list.key_hint().contains("Esc clear"));
        // Inspector attribution keeps an absent result explicit.
        assert_eq!(
            list.selected_row().map(|row| row.tool.as_str()),
            Some("tool-check")
        );
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 32)).unwrap();
        terminal
            .draw(|frame| list.draw(frame, frame.area(), "Operations"))
            .unwrap();
        let screen = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(screen.contains("Result"));
        assert!(!screen.contains("Unreported"));
        assert!(!screen.contains("Worker"));
        assert!(screen.contains("Filter page"));
        assert!(!screen.contains("Exact tool and target not shown"));
        assert!(!screen.contains("Observed server"));
        let next_rows = ["tool-check", "tool-other"]
            .into_iter()
            .map(|tool| OperationRow {
                time: "2026-11-24 00:00:00Z".into(),
                server: None,
                tool: tool.into(),
                result: Some("succeeded".into()),
                latency: None,
                activity: vec![],
                evidence: vec![],
                mcp_event: None,
                identity: None,
            })
            .collect();
        let mut older = Browser::new([(id, next_rows)].into(), None);
        older.inherit_filters(&browser);
        let prior = older.panes.values().next().unwrap();
        assert_eq!(prior.search.query(), "tool-check");
        assert_eq!(prior.visible.len(), 1);
        assert_eq!(
            prior.selected_row().map(|row| row.tool.as_str()),
            Some("tool-check")
        );
    }

    #[test]
    fn secondary_server_sidebar_is_not_repeated_above_operations_or_mcp_calls() {
        let operations = ExtensionId::parse("app.workspace-operations").unwrap();
        let rows = [
            ("github", "search_code", "started"),
            ("github", "search_code", "failed"),
            ("docs", "lookup", "succeeded"),
        ]
        .into_iter()
        .map(|(server, tool, result)| OperationRow {
            time: "2026-11-29 12:34:56Z".into(),
            server: Some(server.into()),
            tool: tool.into(),
            result: Some(result.into()),
            latency: None,
            activity: Vec::new(),
            evidence: Vec::new(),
            mcp_event: None,
            identity: None,
        })
        .collect::<Vec<_>>();
        let mut browser = Browser::new(
            [
                (operations.clone(), rows.clone()),
                (ExtensionId::parse("app.workspace-mcp").unwrap(), rows),
            ]
            .into(),
            None,
        );
        for (id, title) in [
            (operations, "Operations"),
            (ExtensionId::parse("app.workspace-mcp").unwrap(), "MCP"),
        ] {
            let list = browser.panes.get_mut(&id).unwrap();
            for (width, height) in [(120, 30), (120, 36)] {
                let mut terminal =
                    ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height))
                        .unwrap();
                terminal
                    .draw(|frame| list.draw(frame, frame.area(), title))
                    .unwrap();
                let screen = terminal.backend().to_string();
                for absent in [
                    "Observed server",
                    "MCP servers on this page",
                    "Counts are records",
                    "Records",
                    "Error records",
                ] {
                    assert!(
                        !screen.contains(absent),
                        "repeated inventory {absent} at {width}×{height}:\n{screen}"
                    );
                }
                assert!(screen.contains("search_code"), "{screen}");
                assert!(screen.contains("lookup"), "{screen}");
            }
        }
    }

    #[test]
    fn inventory_counts_unreported_server_records_without_joining_a_named_server() {
        let row = |server: Option<&str>, result: &str| OperationRow {
            time: "12:00:00".into(),
            server: server.map(str::to_owned),
            tool: "lookup".into(),
            result: Some(result.into()),
            latency: None,
            activity: vec![],
            evidence: vec![],
            mcp_event: None,
            identity: None,
        };
        let calls = [
            row(None, "started"),
            row(None, "failed"),
            row(Some("Unreported"), "succeeded"),
        ];
        let mut inventory = ServerInventory::new(&calls, None);
        assert_eq!(inventory.rows.len(), 2);
        assert_eq!(inventory.rows[0].name, None);
        assert_eq!(inventory.rows[0].counts, Some((2, 1)));
        assert_eq!(inventory.rows[1].name.as_deref(), Some("Unreported"));
        assert_eq!(inventory.rows[1].counts, Some((1, 0)));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 18)).unwrap();
        terminal
            .draw(|frame| inventory.draw(frame, frame.area()))
            .unwrap();
        let screen = terminal.backend().to_string();
        assert!(
            screen.lines().any(|line| {
                line.contains("Name unreported")
                    && line
                        .trim_matches('"')
                        .split_whitespace()
                        .rev()
                        .take(2)
                        .eq(["1", "2"])
            }),
            "{screen}"
        );
    }

    #[test]
    fn inventory_shows_idle_declarations_at_all_widths_without_changing_call_selection() {
        let pane = ExtensionId::parse("app.workspace-mcp").unwrap();
        let calls = vec![OperationRow {
            time: "12:00:00".into(),
            server: Some("shared".into()),
            tool: "chosen-call".into(),
            result: Some("failed".into()),
            latency: None,
            activity: vec![],
            evidence: vec![],
            mcp_event: Some(("source".into(), "call-event".into(), 2)),
            identity: None,
        }];
        let configured = McpInventory {
            servers: vec![
                ConfiguredMcpServer {
                    name: "idle-server".into(),
                    client: "Codex".into(),
                    scope: "User".into(),
                    enabled: None,
                },
                ConfiguredMcpServer {
                    name: "disabled-server".into(),
                    client: "Claude Code".into(),
                    scope: "Project".into(),
                    enabled: Some(false),
                },
                ConfiguredMcpServer {
                    name: "shared".into(),
                    client: "Claude Code".into(),
                    scope: "Project".into(),
                    enabled: None,
                },
            ],
            partial: true,
        };
        let mut browser = Browser::new([(pane.clone(), calls)].into(), Some(configured.clone()));
        let list = browser.panes.get_mut(&pane).unwrap();
        let exact = list.selected_row().unwrap().mcp_event.clone();
        assert!(list.key(KeyCode::Char('i')));
        assert!(list.selected_row().is_none());
        let rows = &list.inventory.as_ref().unwrap().rows;
        assert_eq!(rows.len(), 3);
        // Configured and observed evidence for the same server is one row.
        assert_eq!(rows.iter().filter(|row| row.name() == "shared").count(), 1);
        assert_eq!(rows[0].name(), "disabled-server");
        assert_eq!(rows[0].state(), "Disabled config");
        let idle = rows.iter().find(|row| row.name() == "idle-server").unwrap();
        assert_eq!(idle.state(), "Configured · idle");
        assert_eq!(idle.counts, None);
        let observed = rows.iter().find(|row| row.name() == "shared").unwrap();
        assert_eq!(observed.state(), "Observed & config");
        assert_eq!(observed.counts, Some((1, 1)));

        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let backend = ratatui::backend::TestBackend::new(width, height);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| list.draw(frame, frame.area(), "MCP"))
                .unwrap();
            let display = terminal.backend().to_string();
            let mut expected = vec![
                "idle-server",
                "Configured · idle",
                "Disabled config",
                "Observed & config",
                "Partial configuration",
                "Records",
                "Error records",
            ];
            // At compact widths the selected server keeps its origin in the footer.
            expected.push(if width >= 96 {
                "Codex · User"
            } else {
                "Claude Code · Project"
            });
            for text in expected {
                assert!(display.contains(text), "missing {text} at width {width}");
            }
        }
        assert!(list.key(KeyCode::Esc));
        assert_eq!(list.selected_row().unwrap().mcp_event, exact);
        assert!(list.key(KeyCode::Char('f')));

        let mut search = Browser::new([(pane.clone(), Vec::new())].into(), Some(configured));
        search.show_retained_search("missing tool");
        search.inherit_server_filters(&browser);
        let mut next = Browser::new([(pane.clone(), Vec::new())].into(), None);
        next.inherit_filters(&search);
        for browser in [&mut search, &mut next] {
            let list = browser.panes.get_mut(&pane).unwrap();
            assert_eq!(list.server_filter.as_deref(), Some("shared"));
            assert!(!list.inventory_open);
            assert!(list.key(KeyCode::Char('f')));
            assert!(list.server_filter.is_none());
            let backend = ratatui::backend::TestBackend::new(60, 18);
            let mut terminal = ratatui::Terminal::new(backend).unwrap();
            terminal
                .draw(|frame| list.draw(frame, frame.area(), "MCP"))
                .unwrap();
            let display = terminal.backend().to_string();
            assert!(display.contains("No matching retained calls on this page"));
            assert!(display.contains("Search retained MCP"));
        }
    }

    fn scoped_call(
        session: &str,
        server: Option<&str>,
        tool: &str,
        result: &str,
        latency: Option<&str>,
        event: Option<&str>,
    ) -> OperationRow {
        OperationRow {
            time: "2026-12-31 14:37:22Z".into(),
            server: server.map(str::to_owned),
            tool: tool.into(),
            result: Some(result.into()),
            latency: latency.map(str::to_owned),
            activity: Vec::new(),
            evidence: Vec::new(),
            mcp_event: event.map(|event| ("harness.codex".into(), event.into(), 0)),
            identity: Some(OperationIdentity {
                source_id: "harness.codex".into(),
                session_id: session.into(),
                worker_id: None,
                turn_id: Some("turn-1".into()),
                operation_id: format!("call-{tool}-{event:?}"),
            }),
        }
    }

    #[test]
    fn mcp_groups_calls_by_server_and_operation_with_result_latency_and_exact_link() {
        let scope = McpScope {
            source_id: "harness.codex".into(),
            session_id: "session-a".into(),
            worker_id: None,
        };
        let rows = vec![
            scoped_call(
                "session-a",
                Some("github"),
                "search_code",
                "started",
                None,
                Some("event-start"),
            ),
            scoped_call(
                "session-a",
                Some("github"),
                "search_code",
                "failed",
                Some("420 ms"),
                Some("event-failed"),
            ),
            scoped_call(
                "session-a",
                Some("docs"),
                "lookup",
                "succeeded",
                Some("12 ms"),
                Some("event-docs"),
            ),
            // Foreign session and unscoped row must not enter this view.
            scoped_call(
                "session-b",
                Some("github"),
                "search_code",
                "failed",
                Some("1 ms"),
                Some("event-foreign"),
            ),
        ];
        let configured = McpInventory {
            servers: vec![ConfiguredMcpServer {
                name: "github".into(),
                client: "Codex".into(),
                scope: "User".into(),
                enabled: None,
            }],
            partial: false,
        };
        let calls = McpCalls::new(&rows, Some(&configured), Some(&scope));
        let groups: Vec<_> = calls
            .groups()
            .iter()
            .map(|group| {
                (
                    group.server.as_deref(),
                    group.operation.as_str(),
                    group
                        .calls
                        .iter()
                        .map(|call| {
                            (
                                call.result.as_deref(),
                                call.latency.as_deref(),
                                call.exact_call_link().map(|link| link.1.as_str()),
                            )
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        assert_eq!(
            groups,
            [
                (
                    Some("docs"),
                    "lookup",
                    vec![(Some("succeeded"), Some("12 ms"), Some("event-docs"))]
                ),
                (
                    Some("github"),
                    "search_code",
                    vec![
                        (Some("started"), None, Some("event-start")),
                        (Some("failed"), Some("420 ms"), Some("event-failed")),
                    ]
                ),
            ]
        );
        // Inventory is a separate collection; counts come only from scoped
        // calls and empty error counts stay absent rather than zero.
        let inventory: Vec<_> = calls
            .inventory()
            .iter()
            .map(|server| {
                (
                    server.server.as_deref(),
                    server.records,
                    server.errors,
                    server.origin.clone(),
                )
            })
            .collect();
        assert_eq!(
            inventory,
            [
                (
                    Some("docs"),
                    1.into(),
                    None,
                    vec!["Recorded on this page".to_owned()]
                ),
                (
                    Some("github"),
                    2.into(),
                    Some(1),
                    vec!["Codex · User".to_owned()]
                ),
            ]
        );
        // Search matches call fields only, never the inventory origin.
        assert_eq!(calls.search("github failed").len(), 1);
        assert_eq!(
            calls.search("github failed")[0].latency.as_deref(),
            Some("420 ms")
        );
        assert!(calls.search("Codex User").is_empty());
        assert!(calls.search("event-foreign").is_empty());
        // Exact trace link requires a retained call event; calls without it
        // offer no trace jump.
        let unlinked = scoped_call("session-a", Some("docs"), "lookup", "failed", None, None);
        let unlinked = McpCalls::new(&[unlinked], None, Some(&scope));
        assert!(unlinked.calls().next().unwrap().exact_call_link().is_none());
    }

    #[test]
    fn mcp_empty_session_has_no_foreign_calls_and_inventory_repeats_no_origin_or_zero() {
        let scope = McpScope {
            source_id: "harness.codex".into(),
            session_id: "session-empty".into(),
            worker_id: None,
        };
        let mut foreign = scoped_call(
            "session-other",
            Some("github"),
            "search_code",
            "failed",
            Some("9 ms"),
            Some("event-foreign"),
        );
        let mut unscoped = foreign.clone();
        unscoped.identity = None;
        unscoped.mcp_event = None;
        if let Some(identity) = foreign.identity.as_mut() {
            identity.operation_id = "foreign".into();
        }
        let configured = McpInventory {
            servers: vec![ConfiguredMcpServer {
                name: "github".into(),
                client: "Codex".into(),
                scope: "User".into(),
                enabled: None,
            }],
            partial: false,
        };
        let calls = McpCalls::new(&[foreign, unscoped], Some(&configured), Some(&scope));
        assert!(calls.groups().is_empty());
        assert!(calls.calls().next().is_none());
        assert!(calls.search("github").is_empty());
        let inventory = calls.inventory();
        assert_eq!(inventory.len(), 1);
        assert_eq!(inventory[0].server.as_deref(), Some("github"));
        assert_eq!(inventory[0].records, None);
        assert_eq!(inventory[0].errors, None);
        assert_eq!(inventory[0].origin, ["Codex · User"]);

        // Render inventory at wide width: origin appears once (column), no
        // repeated footer origin, and no "0" error count for an observed
        // server with no failures.
        let rows = vec![scoped_call(
            "session-empty",
            Some("github"),
            "search_code",
            "succeeded",
            Some("7 ms"),
            Some("event-ok"),
        )];
        let inventory_model = McpInventory {
            servers: Vec::new(),
            partial: false,
        };
        let mut browser = Browser::new(
            [(ExtensionId::parse("app.workspace-mcp").unwrap(), rows)].into(),
            Some(inventory_model),
        );
        let list = browser
            .panes
            .get_mut(&ExtensionId::parse("app.workspace-mcp").unwrap())
            .unwrap();
        assert!(list.key(KeyCode::Char('i')));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 32)).unwrap();
        terminal
            .draw(|frame| list.draw(frame, frame.area(), "MCP"))
            .unwrap();
        let screen = terminal.backend().to_string();
        assert!(screen.contains("Recorded on this page"));
        assert_eq!(
            screen.matches("Recorded on this page").count(),
            1,
            "{screen}"
        );
        assert!(
            !screen.lines().any(|line| {
                line.trim_matches('"')
                    .split_whitespace()
                    .rev()
                    .take(2)
                    .eq(["0", "1"])
            }),
            "zero error count shown: {screen}"
        );
    }

    fn command_row(
        result: &str,
        evidence: Vec<(&str, &str)>,
        latency: Option<&str>,
    ) -> OperationRow {
        OperationRow {
            time: "2026-12-31 14:37:22Z".into(),
            server: None,
            tool: "Shell command".into(),
            result: Some(result.into()),
            latency: latency.map(str::to_owned),
            activity: Vec::new(),
            evidence: evidence
                .into_iter()
                .map(|(label, value)| MetricRow {
                    label: label.into(),
                    value: value.into(),
                })
                .collect(),
            mcp_event: None,
            identity: Some(OperationIdentity {
                source_id: "harness.codex".into(),
                session_id: "session-a".into(),
                worker_id: None,
                turn_id: Some("turn-1".into()),
                operation_id: "call-1".into(),
            }),
        }
    }

    #[test]
    fn operation_table_command_detail_shows_only_retained_fields_and_reveal_model() {
        let row = command_row(
            "failed",
            vec![
                ("Command", "cargo test"),
                ("Target", "./src"),
                ("Exit code", "101"),
                ("Output", "Available · C reads permitted output"),
            ],
            Some("1.2 s"),
        );
        let fields = row.conditional_detail_fields();
        assert_eq!(
            fields,
            vec![
                ("Command", "cargo test".to_owned()),
                ("Target", "./src".to_owned()),
                ("Duration", "1.2 s".to_owned()),
                ("Exit code", "101".to_owned()),
                ("Output", "Available · C reads permitted output".to_owned()),
            ]
        );
        assert_eq!(row.exit_code(), Some(101));
        let reveal = row.reveal_model().expect("retained output reveal");
        assert_eq!(reveal.kind, OperationRevealKind::Command);
        assert_eq!(reveal.identity.as_ref().unwrap().operation_id, "call-1");
        assert_eq!(reveal.label, "Shell command");

        // Absent exit, target, duration and output are omitted; invalid exit
        // text is never coerced into a number; no dead reveal is offered.
        let bare = command_row("failed", vec![("Exit code", "not-a-number")], None);
        assert_eq!(bare.exit_code(), None);
        assert_eq!(bare.duration(), None);
        let fields = bare.conditional_detail_fields();
        assert!(fields.iter().all(|(label, _)| {
            !matches!(*label, "Exit code" | "Target" | "Duration" | "Output")
        }));
        assert!(bare.reveal_model().is_none());

        // Expanded detail renders the conditional command fields, omits
        // server/latency dash columns, and advertises C output only when the
        // exact reveal model is available.
        let pane = ExtensionId::parse("app.session-operations").unwrap();
        // Rows are stored newest-first; selection starts at the first row.
        let mut browser = Browser::new(
            [(pane.clone(), vec![bare.clone(), row.clone()])].into(),
            None,
        );
        let list = browser.panes.get_mut(&pane).unwrap();
        assert!(list.key(KeyCode::Enter));
        assert!(list.key_hint().contains("C output"));
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 36)).unwrap();
        terminal
            .draw(|frame| list.draw(frame, frame.area(), "Operations"))
            .unwrap();
        let screen = terminal.backend().to_string();
        for expected in [
            "Command",
            "cargo test",
            "Target",
            "./src",
            "Duration",
            "1.2 s",
            "Exit code",
            "101",
            "Output",
            "Available",
        ] {
            assert!(screen.contains(expected), "missing {expected}:\n{screen}");
        }
        assert!(!screen.contains("Server"), "{screen}");
        assert!(!screen.contains("Unreported"), "{screen}");
        assert!(!screen.contains("—"), "{screen}");

        // A bare command expands with no dead output hint and no placeholder.
        assert!(list.key(KeyCode::Esc));
        assert!(list.key(KeyCode::Down));
        assert!(list.key(KeyCode::Enter));
        assert_eq!(list.key_hint(), "# references · ↑↓ scroll · Esc back");
        assert!(
            list.selected_row()
                .unwrap()
                .conditional_detail_fields()
                .is_empty()
        );
        // Exact identity is required for command reveal; MCP reveal needs the
        // exact recorded call event link.
        let mut no_identity = row;
        no_identity.identity = None;
        assert!(no_identity.reveal_model().is_none());
        let mcp = OperationRow {
            time: "12:00:00".into(),
            server: Some("github".into()),
            tool: "search".into(),
            result: Some("failed".into()),
            latency: None,
            activity: Vec::new(),
            evidence: Vec::new(),
            mcp_event: Some(("harness.codex".into(), "event-9".into(), 3)),
            identity: None,
        };
        let reveal = mcp.reveal_model().expect("exact MCP call link");
        assert_eq!(reveal.kind, OperationRevealKind::Mcp);
        assert_eq!(
            reveal.call_ref,
            Some(("harness.codex".into(), "event-9".into(), 3))
        );
        let unlinked = OperationRow {
            mcp_event: None,
            ..mcp
        };
        assert!(unlinked.reveal_model().is_none());
    }
}
