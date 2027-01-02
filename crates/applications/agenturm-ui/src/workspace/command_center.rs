//! Full-width task navigation; inspectors open through the normal history stack.
use super::navigation::{self, Pointer, Target};
use super::*;
use agenturm_kernel::native_review::NativeRequestKind;
use agenturm_kernel::work_summary::{CoverageReason, SummaryValue};
use ratatui::widgets::HighlightSpacing;
use std::{collections::BTreeMap, ops::Range};

pub(crate) mod decision_layout;
pub(in crate::workspace) mod home;

const COMMAND_CENTER_MIN_WIDTH: u16 = 60;
const COMMAND_CENTER_MIN_HEIGHT: u16 = 18;

/// Agent names are observed labels, not fixed identifiers. "Claude Code" is
/// eleven cells, so give the column that plus a trailing cell instead of
/// truncating a recognizable agent to "Claude Co…". The extra cell is the
/// widest that still leaves a mixed-provider roster legible at the minimum
/// supported terminal width.
pub(super) const AGENT_COLUMN_WIDTH: u16 = 12;

/// Keep every task title scannable on one line, even on a very wide terminal.
/// The full title remains in the selected-task pane.
const TASK_TITLE_CELLS: u16 = 64;

/// A running lifecycle with no recorded activity for this long is shown as a
/// last-reported state, not current work. Long builds still refresh their turn.
const WORKING_STALE_AFTER_NS: u64 = 2 * 60 * 60 * 1_000_000_000;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Grouping {
    #[default]
    Project,
    Source,
    None,
}

impl Grouping {
    pub(super) fn next(self) -> Self {
        match self {
            Self::Project => Self::Source,
            Self::Source => Self::None,
            Self::None => Self::Project,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::Project => "Project",
            Self::Source => "Source",
            Self::None => "None",
        }
    }
}

pub(super) fn project(row: &RecordedSession) -> &str {
    row.project_path
        .as_deref()
        .filter(|p| row.project_origin.is_some() && !p.trim().is_empty())
        .unwrap_or("No recorded project")
}

pub(super) fn provider(row: &RecordedSession) -> &str {
    row.provider_display_name
        .as_deref()
        .filter(|label| usable_name(row, label))
        .map_or_else(|| legacy_provider_label(&row.harness_id), str::trim)
}

/// One provider/runtime display label path for both roster rows and app
/// projections. Configured display names win; OTLP sources keep their
/// transport label; otherwise use the existing presentation aliases.
pub(crate) fn provider_label_for_source(source: &str, configured: Option<&str>) -> String {
    configured
        .filter(|label| usable_provider_label(source, label))
        .map(str::trim)
        .map_or_else(|| legacy_provider_label(source).to_owned(), str::to_owned)
}

fn legacy_provider_label(source: &str) -> &'static str {
    // These legacy aliases are for presentation only; in particular, they
    // do not establish a configured source binding or grant handoff authority.
    if source.starts_with("otlp.") {
        return "OTLP";
    }
    let source = source_family(source);
    let family = source.strip_prefix("harness.").unwrap_or(source);
    let root = family.split('.').next().unwrap_or(family);
    match root {
        "codex" => "Codex",
        "claude" => "Claude Code",
        "pi" => "Pi",
        "kiro" => "Kiro",
        "opencode" => "OpenCode",
        _ => "Agent",
    }
}

fn usable_provider_label(source: &str, text: &str) -> bool {
    let text = text.trim();
    !text.is_empty()
        && !text.chars().any(char::is_control)
        && !(matches!(text.len(), 32 | 64) && text.bytes().all(|b| b.is_ascii_hexdigit()))
        && !crate::display_title::uuid(text.as_bytes())
        && text != source
}

fn usable_name(row: &RecordedSession, text: &str) -> bool {
    usable_provider_label(&row.harness_id, text)
        && ![
            Some(row.session_id.as_str()),
            row.worker_id.as_deref(),
            row.turn_id.as_deref(),
            row.parent_session_id.as_deref(),
        ]
        .into_iter()
        .flatten()
        .any(|key| text.trim() == key)
}

fn fallback_name(provider: &str, worker: bool) -> String {
    match (provider, worker) {
        ("Agent", true) => "Worker".into(),
        (_, true) => format!("{provider} worker"),
        (_, false) => format!("{provider} session"),
    }
}

fn recorded_name(row: &RecordedSession) -> Option<&str> {
    let nickname = row
        .native_context
        .as_deref()
        .and_then(|c| c.agent_name.as_deref());
    [row.task_title.as_deref(), nickname]
        .into_iter()
        .flatten()
        .find(|text| usable_name(row, text))
}

pub(super) fn name(row: &RecordedSession) -> std::borrow::Cow<'_, str> {
    if let Some(title) = recorded_name(row) {
        return crate::human_task_title(title.trim()).into();
    }
    let provider = provider(row);
    let mut label = fallback_name(provider, row.worker_id.is_some());
    if let Some(role) = row
        .native_context
        .as_deref()
        .and_then(|context| context.agent_role.as_deref())
        .filter(|value| {
            usable_name(row, value)
                && *value != provider
                && !(row.worker_id.is_some() && value.eq_ignore_ascii_case("worker"))
        })
    {
        label.push_str(&format!(" · {role}"));
    }
    if row.project_origin.is_some()
        && let Some(project) = row
            .project_path
            .as_deref()
            .and_then(|path| std::path::Path::new(path).file_name())
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
    {
        label.push_str(&format!(" · {project}"));
    }
    label.into()
}

pub(super) fn roster_activity(row: &RecordedSession) -> Option<&str> {
    if row
        .task_title
        .as_deref()
        .is_some_and(|v| usable_name(row, v))
    {
        return None;
    }
    row.native_context
        .as_deref()?
        .last_activity
        .as_deref()
        .filter(|v| !v.trim().is_empty())
}

#[allow(dead_code)]
pub(super) fn group(row: &RecordedSession, grouping: Grouping) -> &str {
    match grouping {
        Grouping::Project => project(row),
        Grouping::Source => &row.harness_id,
        Grouping::None => "All tasks",
    }
}

#[allow(dead_code)]
fn status_band_label(rank: u8) -> &'static str {
    match rank {
        4 => "Working",
        3 => "Requests",
        2 => "Ready",
        1 => "Attention",
        _ => "Other",
    }
}

type OwnerKey = (String, String, Option<String>);

fn owner_key(row: &RecordedSession) -> OwnerKey {
    (
        row.harness_id.clone(),
        row.session_id.clone(),
        row.worker_id.clone(),
    )
}

/// Catalog-wide presentation facts, independent of which tasks are visible.
#[derive(Default)]
pub(crate) struct CatalogLabels {
    projects: HashMap<String, String>,
    owner_projects: BTreeMap<OwnerKey, String>,
    names: BTreeMap<OwnerKey, String>,
    providers: HashMap<String, String>,
    // Keep assigned numbers even if a row is temporarily outside the catalog page.
    numbers: BTreeMap<String, BTreeMap<OwnerKey, usize>>,
    history: Option<(Option<String>, Option<agenturm_kernel::ReadIncarnation>)>,
    mixed_providers: bool,
}

pub(crate) struct CatalogOwner<'a> {
    pub name: &'a str,
    pub project: Option<&'a str>,
    pub runtime: &'a str,
}

impl CatalogLabels {
    pub(super) fn update(&mut self, sessions: &[RecordedSession]) {
        if let Some(first) = sessions.first() {
            let history = (
                first.history_identity.clone(),
                first.snapshot_id.incarnation(),
            );
            if self.history.as_ref() != Some(&history) {
                self.numbers.clear();
                self.history = Some(history);
            }
        }
        let paths: BTreeSet<_> = sessions.iter().map(project).collect();
        let mut suffix_counts = HashMap::new();
        for &path in &paths {
            // Count distinct raw paths that equal the suffix or end in
            // `/{suffix}`, just as the original disambiguation did.
            for suffix in
                std::iter::once(path).chain(path.match_indices('/').map(|(i, _)| &path[i + 1..]))
            {
                *suffix_counts.entry(suffix).or_insert(0usize) += 1;
            }
        }
        let projects = paths
            .into_iter()
            .map(|path| {
                let mut label = None;
                if path != "No recorded project" {
                    let parts = path
                        .split('/')
                        .filter(|part| !part.is_empty())
                        .collect::<Vec<_>>();
                    for depth in 1..=parts.len() {
                        let suffix = parts[parts.len() - depth..].join("/");
                        let own_suffix = path == suffix
                            || path.strip_suffix(&suffix).is_some_and(|p| p.ends_with('/'));
                        if suffix_counts.get(suffix.as_str()).copied().unwrap_or(0)
                            == usize::from(own_suffix)
                        {
                            label = Some(visible_text(&suffix));
                            break;
                        }
                    }
                }
                (path.to_owned(), label.unwrap_or_else(|| visible_text(path)))
            })
            .collect();
        self.projects = projects;
        self.mixed_providers = sessions.first().is_some_and(|first| {
            let first = provider(first);
            sessions.iter().any(|row| provider(row) != first)
        });
        self.providers = sessions
            .iter()
            .map(|row| (row.harness_id.clone(), provider(row).into()))
            .collect();

        let rows: BTreeMap<_, _> = sessions.iter().map(|row| (owner_key(row), row)).collect();
        self.owner_projects = rows
            .iter()
            .filter_map(|(key, row)| Some((key.clone(), self.project_name(row)?.to_owned())))
            .collect();
        self.names = rows
            .iter()
            .map(|(key, row)| {
                let child_name = row.display_name();
                let parent = row
                    .parent_session_id
                    .as_ref()
                    .filter(|parent| {
                        *parent != &row.session_id
                            && row.relationship_kind == Some(RelationshipKind::Delegated)
                    })
                    .and_then(|parent| rows.get(&(key.0.clone(), parent.clone(), None)));
                let name = parent.map_or_else(
                    || child_name.to_string(),
                    |parent| format!("{} › {child_name}", parent.display_name()),
                );
                (key.clone(), name)
            })
            .collect();
        add_distinguishing_labels(&mut self.names, |key| {
            let row = rows[key];
            row.project_origin
                .and_then(|_| self.projects.get(project(row)).cloned())
        });
        add_distinguishing_labels(&mut self.names, |key| Some(provider(rows[key]).to_owned()));
        for (label, keys) in label_groups(&self.names) {
            if keys.len() > 1 || self.numbers.contains_key(&label) {
                let numbers = self.numbers.entry(label).or_default();
                for key in keys {
                    let next = numbers.len() + 1;
                    let number = numbers.entry(key.clone()).or_insert(next);
                    let kind = if key.2.is_some() { "Worker" } else { "Session" };
                    let name = self
                        .names
                        .get_mut(&key)
                        .expect("group contains an owner label");
                    let row = rows[&key];
                    if recorded_name(row).is_none() && row.parent_session_id.is_none() {
                        // "Pi session 2 · storefront", not "Pi session · storefront · Session 2".
                        let prefix = fallback_name(provider(row), key.2.is_some());
                        name.insert_str(prefix.len(), &format!(" {number}"));
                    } else {
                        name.push_str(&format!(" · {kind} {number}"));
                    }
                }
            }
        }
    }

    pub(super) fn session_name<'a>(
        &'a self,
        row: &'a RecordedSession,
    ) -> std::borrow::Cow<'a, str> {
        self.names
            .get(&owner_key(row))
            .map_or_else(|| row.display_name(), |name| name.as_str().into())
    }

    pub(super) fn project_name(&self, row: &RecordedSession) -> Option<&str> {
        row.project_origin
            .and_then(|_| self.projects.get(project(row)).map(String::as_str))
    }

    pub(crate) fn request_context(&self, owner: &WorkAnchor) -> String {
        let provider = self.owner_provider(&owner.source);
        let key = (
            owner.source.clone(),
            owner.session.clone(),
            owner.worker.clone(),
        );
        self.names.get(&key).map_or_else(
            || fallback_name(&provider, owner.worker.is_some()),
            |name| {
                if name.split(" · ").any(|part| part == provider) {
                    name.clone()
                } else {
                    format!("{provider} · {name}")
                }
            },
        )
    }

    /// Safe provider label for an exact source, including sources outside the
    /// currently loaded catalog page.
    pub(crate) fn owner_provider(&self, source: &str) -> String {
        self.providers
            .get(source)
            .map_or_else(|| legacy_provider_label(source).to_owned(), Clone::clone)
    }

    /// Project label for the exact owner key. Workers and reused session IDs
    /// never borrow another owner's project.
    pub(crate) fn owner_project(&self, owner: &WorkAnchor) -> Option<&str> {
        let key = (
            owner.source.clone(),
            owner.session.clone(),
            owner.worker.clone(),
        );
        self.owner_projects.get(&key).map(String::as_str)
    }

    /// Human owner label that always retains a recorded project when known,
    /// so handoff From/To and duplicate saved tasks identify the same owner.
    pub(crate) fn owner_context(&self, owner: &WorkAnchor) -> String {
        let context = self.request_context(owner);
        let Some(project) = self.owner_project(owner) else {
            return context;
        };
        if context.ends_with(&format!(" · {project}")) {
            context
        } else {
            format!("{context} · {project}")
        }
    }

    #[cfg(test)]
    pub(crate) fn insert_test_owner(
        &mut self,
        source: &str,
        session: &str,
        worker: Option<&str>,
        name: &str,
        project: &str,
        runtime: &str,
    ) {
        let key = (
            source.to_owned(),
            session.to_owned(),
            worker.map(str::to_owned),
        );
        self.names.insert(key.clone(), name.to_owned());
        self.owner_projects.insert(key, project.to_owned());
        self.providers.insert(source.to_owned(), runtime.to_owned());
    }

    pub(crate) fn exact_owner(
        &self,
        source: &str,
        session: &str,
        worker: Option<&str>,
    ) -> Option<CatalogOwner<'_>> {
        let key = (
            source.to_owned(),
            session.to_owned(),
            worker.map(str::to_owned),
        );
        Some(CatalogOwner {
            name: self.names.get(&key)?,
            project: self.owner_projects.get(&key).map(String::as_str),
            runtime: self.evidence_runtime(source),
        })
    }

    pub(crate) fn evidence_owner(
        &self,
        source: &str,
        session: Option<&str>,
        worker: Option<&str>,
    ) -> (&str, std::borrow::Cow<'_, str>) {
        let provider = self.evidence_runtime(source);
        let Some(session) = session else {
            return ("Source-scoped evidence", provider.into());
        };
        if let Some(owner) = self.exact_owner(source, session, worker) {
            let context = match owner.project {
                Some(project) if !owner.name.split(" · ").any(|part| part == project) => {
                    format!("{} · {project}", owner.runtime).into()
                }
                _ => owner.runtime.into(),
            };
            return (owner.name, context);
        }
        let fallback = if worker.is_some() {
            "Worker outside catalog"
        } else {
            "Session outside catalog"
        };
        (fallback, provider.into())
    }

    pub(crate) fn evidence_runtime(&self, source: &str) -> &str {
        match self.providers.get(source).map(String::as_str) {
            Some(label) if label != "Agent" => label,
            _ if source.starts_with("otlp.") => "OTLP",
            Some(label) => label,
            None => match legacy_provider_label(source) {
                "Agent" => "Source outside catalog",
                provider => provider,
            },
        }
    }
}

fn label_groups(names: &BTreeMap<OwnerKey, String>) -> BTreeMap<String, Vec<OwnerKey>> {
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (key, label) in names {
        groups
            .entry(label.to_lowercase())
            .or_default()
            .push(key.clone());
    }
    groups
}

fn add_distinguishing_labels(
    names: &mut BTreeMap<OwnerKey, String>,
    suffix: impl Fn(&OwnerKey) -> Option<String>,
) {
    for (_, keys) in label_groups(names)
        .into_iter()
        .filter(|(_, keys)| keys.len() > 1)
    {
        let parts = keys.iter().map(&suffix).collect::<Vec<_>>();
        if parts.iter().skip(1).any(|value| value != &parts[0]) {
            for (key, part) in keys.into_iter().zip(parts) {
                if let Some(part) = part {
                    names
                        .get_mut(&key)
                        .expect("group contains an owner label")
                        .push_str(&format!(" · {part}"));
                }
            }
        }
    }
}

/// A selectable Home row, indexed into the exact catalog from which it was built.
/// Headers and blank lines are presentation only, so they cannot be selected.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HomeRow {
    Request { session: usize, request: usize },
    Review { session: usize },
    Working { session: usize },
    MoreRequests,
}

impl HomeRow {
    pub(crate) fn session(self) -> Option<usize> {
        match self {
            Self::Request { session, .. }
            | Self::Review { session }
            | Self::Working { session } => Some(session),
            Self::MoreRequests => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RequestCoverage {
    Checking,
    Incomplete,
    Known,
    EmptyCatalog,
}

/// Working-first projection of the catalog; independent of roster filters,
/// collapsed groups and display labels. Row references remain snapshot-bound.
#[derive(Debug)]
pub struct HomeSections {
    pub needs_you: Vec<HomeRow>,
    pub for_review: Vec<HomeRow>,
    pub working: Vec<HomeRow>,
    pub request_coverage: RequestCoverage,
}

impl Default for HomeSections {
    fn default() -> Self {
        Self::from_catalog(None)
    }
}

impl HomeSections {
    pub fn from_catalog(catalog: Option<&SessionCatalog>) -> Self {
        let mut home = Self {
            needs_you: Vec::new(),
            for_review: Vec::new(),
            working: Vec::new(),
            request_coverage: RequestCoverage::Checking,
        };
        let Some(catalog) = catalog else { return home };
        home.request_coverage = if catalog.sessions.is_empty() {
            RequestCoverage::EmptyCatalog
        } else if catalog.sessions.iter().all(|row| row.pending_status_known) {
            RequestCoverage::Known
        } else if catalog.notice.is_some()
            || catalog
                .sessions
                .iter()
                .any(|row| row.pending_status_known || !row.pending_requests.is_empty())
        {
            RequestCoverage::Incomplete
        } else {
            RequestCoverage::Checking
        };
        let mut occurrences = BTreeSet::new();
        let mut waiting_turns = BTreeSet::new();
        for (session, row) in catalog.sessions.iter().enumerate() {
            for (request, item) in row.pending_requests.iter().enumerate() {
                if item.owner.source != row.harness_id || item.owner.session != row.session_id {
                    continue;
                }
                if occurrences.insert(request_key(item)) {
                    waiting_turns.insert(anchor_key(&item.owner));
                    home.needs_you.push(HomeRow::Request { session, request });
                }
            }
        }
        home.needs_you.sort_by(|a, b| {
            let request = |row| match row {
                HomeRow::Request { session, request } => {
                    &catalog.sessions[session].pending_requests[request]
                }
                _ => unreachable!("waiting section contains requests only"),
            };
            let (a, b) = (request(*a), request(*b));
            (a.timestamp == 0, a.timestamp, request_key(a)).cmp(&(
                b.timestamp == 0,
                b.timestamp,
                request_key(b),
            ))
        });
        if catalog.request_continuation.is_some() {
            home.needs_you.push(HomeRow::MoreRequests);
        }
        for (session, row) in catalog.sessions.iter().enumerate() {
            let mut in_review = false;
            if row.review_status_known
                && !row.reviewed
                && let Some(review) = &row.home_evidence.review
                && review.changed_at_unix_ns > 0
                && catalog.local_day.contains(&review.changed_at_unix_ns)
                && review.turn.harness_id == row.harness_id
                && review.turn.session_id == row.session_id
                && review.turn.snapshot_id == row.snapshot_id
                && !waiting_turns.contains(&(
                    review.turn.harness_id.as_str(),
                    review.turn.session_id.as_str(),
                    review.turn.worker_id.as_deref(),
                    Some(review.turn.turn_id.as_str()),
                ))
            {
                home.for_review.push(HomeRow::Review { session });
                in_review = true;
            }
            if !in_review
                && !stale_working(row)
                && matches!(
                    row.state.as_deref(),
                    Some("started" | "running" | "restored")
                )
                && row.home_evidence.working_at_unix_ns.is_some()
                && !waiting_turns.contains(&(
                    row.harness_id.as_str(),
                    row.session_id.as_str(),
                    row.worker_id.as_deref(),
                    row.turn_id.as_deref(),
                ))
            {
                home.working.push(HomeRow::Working { session });
            }
        }
        let order_by = |rows: &mut [HomeRow], time: fn(&RecordedSession) -> Option<u64>| {
            rows.sort_by(|a, b| {
                let (a, b) = (
                    &catalog.sessions[a.session().expect("summary has owner")],
                    &catalog.sessions[b.session().expect("summary has owner")],
                );
                time(b).cmp(&time(a)).then_with(|| {
                    (&a.harness_id, &a.session_id, &a.worker_id).cmp(&(
                        &b.harness_id,
                        &b.session_id,
                        &b.worker_id,
                    ))
                })
            });
        };
        order_by(&mut home.for_review, |row| {
            row.home_evidence
                .review
                .as_ref()
                .map(|review| review.changed_at_unix_ns)
        });
        order_by(&mut home.working, |row| {
            row.home_evidence.working_at_unix_ns
        });
        home
    }

    pub fn rows(&self) -> impl Iterator<Item = HomeRow> + Clone + '_ {
        self.working
            .iter()
            .chain(&self.needs_you)
            .chain(&self.for_review)
            .copied()
    }
}

type AnchorKey<'a> = (&'a str, &'a str, Option<&'a str>, Option<&'a str>);

fn anchor_key(anchor: &WorkAnchor) -> AnchorKey<'_> {
    (
        &anchor.source,
        &anchor.session,
        anchor.worker.as_deref(),
        anchor.turn.as_deref(),
    )
}

fn request_key(request: &RequestEntry) -> (AnchorKey<'_>, &str, u32) {
    (
        anchor_key(&request.owner),
        &request.event_id,
        request.revision,
    )
}

#[derive(Default)]
pub(super) struct FilterCounts {
    today: usize,
    history: usize,
    filters: [usize; Filter::ORDER.len()],
    failed_runs: usize,
}

impl FilterCounts {
    /// A chip counts matches if *only that dimension* changes. Count owners
    /// before folding the tree; the same pass produces the actual table input.
    #[allow(dead_code)]
    pub(super) fn project(agents: &AgentList, catalog: &SessionCatalog) -> (Self, Vec<usize>) {
        let mut counts = Self::default();
        let mut matching = Vec::new();
        let query = agents.search.trim().to_lowercase();
        for (index, row) in catalog.sessions.iter().enumerate() {
            if !agents.in_identity_scope(row) || !agents.matches_search(row, &query) {
                continue;
            }
            let today = TimeScope::Today.accepts(row.updated_at_unix_ns, &catalog.local_day);
            let state = agents.filter.accepts(row);
            let failed_run = failed_or_interrupted_run(row);
            let runs_match = !agents.failed_runs_only || failed_run;
            if state && runs_match {
                counts.history += 1;
                counts.today += usize::from(today);
            }
            if agents.time_scope == TimeScope::Today && !today {
                continue;
            }
            counts.failed_runs += usize::from(state && failed_run);
            if runs_match {
                for filter in Filter::ORDER {
                    counts.filters[filter as usize] += usize::from(filter.accepts(row));
                }
                if state {
                    matching.push(index);
                }
            }
        }
        (counts, matching)
    }
}

#[derive(Default)]
pub(super) struct Roster {
    counts: FilterCounts,
    pub(super) rows: Vec<DisplayRow>,
    /// Map selection in the task list to the display row, including headings.
    pub(super) task_rows: Vec<usize>,
}

pub(super) enum DisplayRow {
    Group(String),
    Task { position: usize, height: u16 },
    More,
}

impl DisplayRow {
    fn height(&self) -> u16 {
        match self {
            Self::Task { height, .. } => *height,
            _ => 1,
        }
    }
}

#[allow(dead_code)]
impl Roster {
    /// Rebuild only when the roster inputs change, never on scroll or resize.
    pub(super) fn new(agents: &AgentList, counts: FilterCounts) -> Self {
        let mut roster = Self {
            counts,
            ..Self::default()
        };
        let Some(catalog) = &agents.catalog else {
            return roster;
        };
        let heading_rank =
            |item: &AgentRow| (agents.grouping != Grouping::None).then_some(item.status_rank);
        let mut groups = HashMap::new();
        for item in &agents.visible {
            let row = &catalog.sessions[item.index];
            let key = (heading_rank(item), group(row, agents.grouping));
            *groups.entry(key).or_insert(0usize) += 1;
        }
        let mut previous = None;
        for (position, item) in agents.visible.iter().enumerate() {
            let row = &catalog.sessions[item.index];
            let key = (heading_rank(item), group(row, agents.grouping));
            if previous != Some(key) {
                let label = match agents.grouping {
                    Grouping::Project => agents
                        .catalog_labels
                        .projects
                        .get(key.1)
                        .map(String::as_str),
                    Grouping::Source => Some(provider(row)),
                    Grouping::None => None,
                };
                let label =
                    label.map_or_else(|| visible_text(key.1).into(), std::borrow::Cow::Borrowed);
                let heading = if agents.grouping == Grouping::None {
                    format!(" {label} · {}", groups[&key])
                } else {
                    format!(
                        " {label} · {} · {}",
                        groups[&key],
                        status_band_label(item.status_rank)
                    )
                };
                roster.rows.push(DisplayRow::Group(heading));
                previous = Some(key);
            }
            // The roster is a scanning surface: one line per task. Agent
            // context, open requests, outcomes and recent activity live in the
            // selected-task pane and the Last state column.
            let height = 1;
            roster.task_rows.push(roster.rows.len());
            roster.rows.push(DisplayRow::Task { position, height });
        }
        if catalog.older.is_some() && !agents.visible.is_empty() {
            roster.rows.push(DisplayRow::More);
        }
        roster
    }

    pub(super) fn last_offset(&self, capacity: u16) -> usize {
        let mut left = capacity;
        let mut start = self.rows.len();
        for row in self.rows.iter().rev() {
            if row.height() > left {
                break;
            }
            left -= row.height();
            start -= 1;
        }
        start.min(self.rows.len().saturating_sub(1))
    }

    /// Match Table's viewport: start at the retained offset, scroll just
    /// enough to fit the selected row, and allow one partial bottom row.
    /// A distant jump only inspects heights near the two viewport edges.
    fn window(&self, offset: usize, selected: Option<usize>, capacity: u16) -> Range<usize> {
        if self.rows.is_empty() {
            return 0..0;
        }
        let mut start = offset.min(self.rows.len() - 1);
        if let Some(selected) = selected {
            start = start.min(selected);
        }
        let mut end = start;
        let mut left = capacity;
        for row in &self.rows[start..] {
            if row.height() > left {
                break;
            }
            left -= row.height();
            end += 1;
        }
        if let Some(selected) = selected.filter(|&selected| selected >= end) {
            let earliest = start;
            end = selected + 1;
            start = end;
            left = capacity;
            for row in self.rows[earliest..end].iter().rev() {
                if row.height() > left {
                    break;
                }
                left -= row.height();
                start -= 1;
            }
        }
        if left > 0 && end < self.rows.len() {
            end += 1;
        }
        start..end
    }
}

fn filter_lines(agents: &AgentList, area: Rect, pointer: &mut Pointer) -> [Line<'static>; 2] {
    let counts = &agents.roster.counts;
    let count = |value: usize| {
        if agents.catalog.is_some() {
            value.to_string()
        } else {
            "—".to_owned()
        }
    };
    let time_chip = |label: &str, value: usize, active: bool| {
        let label = format!("{label} {}", count(value));
        control(&label, active)
    };
    let today = time_chip(
        "T Today",
        counts.today,
        agents.time_scope == TimeScope::Today,
    );
    let history = time_chip(
        "O History",
        counts.history,
        agents.time_scope == TimeScope::History,
    );
    let group = control(&format!("G Group: {}", agents.grouping.label()), false);
    pointer.span(area, area.x + 1, &today, Target::Key(KeyCode::Char('T')));
    let history_x = area.x + 3 + today.width() as u16;
    pointer.span(area, history_x, &history, Target::Key(KeyCode::Char('O')));
    pointer.span(
        area,
        history_x + history.width() as u16 + 2,
        &group,
        Target::Key(KeyCode::Char('G')),
    );
    let tab = Span::styled("Tab filter", theme::muted());
    pointer.span(
        area,
        history_x + history.width() as u16 + 4 + group.width() as u16,
        &tab,
        Target::Key(KeyCode::Tab),
    );
    let time = Line::from(vec![
        Span::raw(" "),
        today,
        Span::raw("  "),
        history,
        Span::raw("  "),
        group,
        Span::raw("  "),
        tab,
    ]);

    let states = Rect::new(area.x, area.y + 1, area.width, 1);
    let gap = if area.width < 70 { " " } else { "  " };
    let mut spans = vec![Span::styled(" State ", theme::muted())];
    let mut x = states.x + 7;
    let mut add = |span: Span<'static>, target| {
        pointer.span(states, x, &span, target);
        x += (span.width() + gap.len()) as u16;
        spans.push(span);
        spans.push(Span::raw(gap));
    };
    let mut chips = Filter::ORDER
        .iter()
        // A zero bucket carries no decision. Keep All, the active filter and
        // every non-empty state; Tab and the palette still reach hidden ones.
        .filter(|filter| {
            **filter == Filter::All
                || **filter == agents.filter
                || counts.filters[**filter as usize] > 0
        })
        .map(|filter| {
            let label = format!(
                "{} {}",
                filter.label(),
                count(counts.filters[*filter as usize])
            );
            (
                control(&label, agents.filter == *filter),
                Target::Filter(*filter),
            )
        })
        .collect::<Vec<_>>();
    let failed_runs = (counts.failed_runs > 0 || agents.failed_runs_only).then(|| {
        let mut span = control(
            &format!(
                "E {} {}",
                keymap::FAILED_RUNS_LABEL,
                count(counts.failed_runs)
            ),
            agents.failed_runs_only,
        );
        if !agents.failed_runs_only {
            span.style = theme::status("Error");
        }
        span
    });
    let fits = |chips: &[(Span<'_>, Target)]| {
        7 + chips.iter().map(|(span, _)| span.width()).sum::<usize>()
            + gap.len() * (chips.len() - usize::from(failed_runs.is_none()))
            + failed_runs.as_ref().map_or(0, Span::width)
            <= usize::from(area.width)
    };
    if !fits(&chips) && agents.filter != Filter::ToReview {
        chips.pop(); // Y and the Tab cycle still reach To review at the compact breakpoint.
    }
    if fits(&chips) {
        for (span, target) in chips {
            add(span, target);
        }
    } else {
        let label = format!(
            "{} {}",
            agents.filter.label(),
            count(counts.filters[agents.filter as usize])
        );
        add(control(&label, true), Target::Key(KeyCode::Tab));
    }
    if let Some(span) = failed_runs {
        add(span, Target::Key(KeyCode::Char('E')));
    }
    [time, Line::from(spans)]
}

fn control(label: &str, active: bool) -> Span<'static> {
    if active {
        Span::styled(
            format!("[{label}]"),
            theme::foreground(theme::palette().text).add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(label.to_owned(), theme::foreground(theme::palette().text))
    }
}

pub(super) enum RosterStatus {
    Badge(&'static str),
    /// A lifecycle was observed, but outstanding requests haven't been ruled out.
    LastReported(&'static str),
    NoSummary,
}

impl RosterStatus {
    pub(super) fn label(&self) -> Option<&'static str> {
        match self {
            Self::Badge(label) | Self::LastReported(label) => Some(label),
            Self::NoSummary => None,
        }
    }
}

pub(super) fn stale_working(row: &RecordedSession) -> bool {
    matches!(
        row.state.as_deref(),
        Some("running" | "started" | "restored")
    ) && row.updated_at_unix_ns != 0
        && SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .try_into()
            .ok()
            .is_some_and(|now: u64| {
                now.saturating_sub(row.updated_at_unix_ns) > WORKING_STALE_AFTER_NS
            })
}

pub(super) fn status(row: &RecordedSession) -> RosterStatus {
    use RosterStatus::{Badge, LastReported, NoSummary};
    if stale_working(row) {
        return LastReported("Running");
    }
    if !row.pending_requests.is_empty() {
        let approvals = row
            .pending_requests
            .iter()
            .filter(|request| request_kind(request) == Some(NativeRequestKind::Approval))
            .count();
        let inputs = row
            .pending_requests
            .iter()
            .filter(|request| request_kind(request) == Some(NativeRequestKind::UserInput))
            .count();
        return Badge(if approvals == row.pending_requests.len() {
            "Approval"
        } else if inputs == row.pending_requests.len() {
            "Input"
        } else {
            "Request"
        });
    }
    let (badge, recorded) = match row.state.as_deref() {
        Some("failed") => return Badge("Failed"),
        Some("interrupted") => return Badge("Interrupt"),
        Some("waiting") => return Badge("Waiting"),
        Some("blocked") => return Badge("Blocked"),
        Some("running") => ("Working", "Running"),
        Some("started") => ("Working", "Started"),
        Some("restored") => ("Working", "Restored"),
        Some("completed") => ("Ready", "Completed"),
        Some("ended") => ("Ready", "Ended"),
        Some("paused") => ("Paused", "Paused"),
        Some("cancelled" | "canceled") => ("Cancelled", "Cancelled"),
        Some("idle") => ("Inactive", "Idle"),
        Some("stopped") => ("Inactive", "Stopped"),
        Some("closed") => ("Inactive", "Closed"),
        _ => return NoSummary,
    };
    if row.pending_status_known {
        Badge(badge)
    } else {
        LastReported(recorded)
    }
}

fn status_style(row: &RecordedSession) -> Style {
    if !row.pending_requests.is_empty() {
        theme::status("Needs you")
    } else {
        theme::status(row.state.as_deref().unwrap_or_default())
    }
}

fn request_kind(request: &RequestEntry) -> Option<NativeRequestKind> {
    request.kind.or(match request.reason.as_str() {
        "native_approval_request" | "codex_approval_request" | "approval" => {
            Some(NativeRequestKind::Approval)
        }
        "native_user_input_request"
        | "codex_user_input_request"
        | "kiro_interaction_pending"
        | "input"
        | "user_input" => Some(NativeRequestKind::UserInput),
        _ => None,
    })
}

#[cfg(test)]
pub(super) fn attention_context(row: &RecordedSession) -> Option<String> {
    if row.pending_requests.is_empty() {
        return None;
    }

    let latest = row
        .pending_requests
        .iter()
        .max_by_key(|request| request.timestamp)?;
    let mut labels = vec![request_label(latest)];
    if row.pending_requests.len() > 1 {
        labels.push(format!("{} open", row.pending_requests.len()));
    }
    labels.push(age(latest.timestamp));
    if latest.owner.worker.is_some() && latest.owner.worker != row.worker_id {
        labels.push(fallback_name(
            legacy_provider_label(&latest.owner.source),
            true,
        ));
    }
    Some(labels.join(" · "))
}

pub(crate) fn request_label(request: &RequestEntry) -> String {
    match request_kind(request) {
        Some(NativeRequestKind::Approval) => "Approval requested",
        Some(NativeRequestKind::UserInput) => "Input requested",
        None => "Request open",
    }
    .into()
}

fn outcome_label(state: &str) -> Option<&'static str> {
    Some(match state {
        "failed" => "Run failed",
        "interrupted" => "Run interrupted",
        "blocked" => "Blocked",
        "waiting" => "Waiting",
        "cancelled" | "canceled" => "Run cancelled",
        _ => return None,
    })
}

pub(super) fn outcome_context(row: &RecordedSession) -> Option<String> {
    if row.worker_failures_truncated && row.worker_failures.is_empty() {
        return Some("Additional worker outcomes not shown".into());
    }
    if let Some(worker) = row.worker_failures.first() {
        let label = if worker.state == "failed" {
            "Worker failed"
        } else {
            "Worker interrupted"
        };
        let turn = worker
            .turn_id
            .as_deref()
            .map(|turn| format!(" · turn {turn}"))
            .unwrap_or_default();
        return Some(format!("{label} · {}{turn}", worker.worker_id));
    }
    let state = row.state.as_deref()?;
    let label = outcome_label(state)?;
    if state == "failed" {
        if let Some(failure) = provider_failure(row) {
            return Some(failure.to_string());
        }
        if row.reason.as_deref().and_then(display_reason).is_none() {
            return Some("Failure cause not recorded".into());
        }
    }
    let reason = row.reason.as_deref().and_then(display_reason);
    Some(match (state, reason) {
        ("interrupted", None) => format!("{label} — inspect last activity"),
        (_, Some(reason)) => format!("{label} · {reason}"),
        (_, None) => label.to_owned(),
    })
}

fn provider_failure(
    row: &RecordedSession,
) -> Option<agenturm_kernel::provider_failure::ProviderHttpFailure> {
    (row.state.as_deref() == Some("failed")).then_some(())?;
    agenturm_kernel::provider_failure::ProviderHttpFailure::from_reason(row.reason.as_deref()?)
}

fn display_reason(reason: &str) -> Option<&'static str> {
    // Reason codes are machine metadata, not sentences to echo. Recognize
    // legacy values only; the observed run state is enough for other sources.
    Some(match reason {
        "codex_approval_request" | "native_approval_request" | "approval" => "Approval requested",
        "codex_network_permission_revoked" => "Network permission revoked",
        "codex_authentication_failed" => "Provider authentication failed",
        "codex_rate_limited" => "Provider rate limit",
        "codex_context_limit" => "Context limit reached",
        "codex_sandbox_denied" => "Sandbox permission denied",
        "codex_network_error" => "Network error",
        "codex_task_failed" | "claude_error" | "claude_max_tokens" | "pi_stop_error"
        | "pi_stop_length" => "Unclassified task failure",
        "codex_user_input_request"
        | "native_user_input_request"
        | "kiro_interaction_pending"
        | "input"
        | "user_input" => "Input requested",
        "cancelled" | "canceled" | "routine_cancellation" | "kiro_cancelled" => "Run cancelled",
        "user_cancelled" => "User Cancelled",
        "codex_task_aborted" | "codex_turn_aborted" | "pi_stop_aborted" => "Execution stopped",
        _ => return None,
    })
}

fn brand_line(view: &'static str) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            " Agenturm",
            theme::foreground(theme::palette().text).add_modifier(Modifier::BOLD),
        ),
        Span::styled(view, theme::muted()),
        Span::styled("  ·  ", theme::muted()),
        Span::styled(crate::VERSION_BADGE, theme::muted()),
    ])
}

#[cfg(test)]
pub(super) fn draw(
    frame: &mut Frame,
    agents: &mut AgentList,
    pending: bool,
    message: Option<&str>,
    pointer: &mut Pointer,
) {
    super::agents_outcome::draw(frame, agents, pending, message, pointer);
}

pub(super) fn draw_with_review(
    frame: &mut Frame,
    agents: &mut AgentList,
    pending: bool,
    message: Option<&str>,
    pointer: &mut Pointer,
    conversation: Option<&ConversationPage>,
    preview_scroll: &mut usize,
) {
    super::agents_outcome::draw_with_review(
        frame,
        agents,
        pending,
        message,
        pointer,
        conversation,
        preview_scroll,
    );
}

#[cfg(test)]
#[allow(dead_code)]
pub(super) fn draw_full_table(frame: &mut Frame, agents: &mut AgentList) {
    draw_with_window(
        frame,
        agents,
        false,
        None,
        &mut Pointer::default(),
        |roster, _, _, _| 0..roster.rows.len(),
    );
}

#[allow(dead_code)]
fn draw_with_window(
    frame: &mut Frame,
    agents: &mut AgentList,
    pending: bool,
    message: Option<&str>,
    pointer: &mut Pointer,
    window: impl FnOnce(&Roster, usize, Option<usize>, u16) -> Range<usize>,
) {
    let full = frame.area();
    let area = if full.width >= 80 {
        full.inner(ratatui::layout::Margin::new(1, 0))
    } else {
        full
    };
    if area.width < COMMAND_CENTER_MIN_WIDTH || area.height < COMMAND_CENTER_MIN_HEIGHT {
        frame.render_widget(
            Paragraph::new("Terminal too small · need 60×18 or larger · q quit").centered(),
            area,
        );
        return;
    }
    // 120 columns is wide enough for the 64/36 master-detail split while
    // preserving a useful task column. Keep the inspector out of short
    // terminals, where it would compete with the roster for vertical space.
    let show_task_detail = area.width >= 118 && area.height >= 24;
    let [brand, navigation, filters, body, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(2),
    ])
    .areas(area);
    let [identity, appearance] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(17)]).areas(brand);
    frame.render_widget(Paragraph::new(brand_line(" command center")), identity);
    let links = [("F2", "Themes"), ("?", "Help")];
    let strip = crate::components::hints(appearance, &links, |i, hit| {
        pointer.add(hit, Target::Key(KeyCode::F(if i == 0 { 2 } else { 1 })));
    });
    frame.render_widget(Paragraph::new(strip), appearance);
    navigation::view_bar(frame, navigation, Destination::Agents, pointer);
    frame.render_widget(
        Paragraph::new(Vec::from(filter_lines(agents, filters, pointer)))
            .style(surface(theme::palette().surface)),
        filters,
    );
    if agents.help {
        pointer.clear_frame();
        // The shell owns the scrollable reference (`F1` / `?`). A direct render
        // of the command center keeps one deterministic pointer instead of a
        // second, drifting help table.
        frame.render_widget(
            Paragraph::new("F1 / ? opens the scrollable cockpit reference · Esc closes")
                .wrap(Wrap { trim: false })
                .block(panel(" Help ")),
            area,
        );
        return;
    }
    let sessions = agents
        .catalog
        .as_ref()
        .map(|catalog| catalog.sessions.as_slice());
    let (roster_area, detail_area) = if show_task_detail {
        let [roster, divider, detail] = Layout::horizontal([
            Constraint::Fill(2),
            Constraint::Length(1),
            Constraint::Fill(1),
        ])
        .areas(body);
        crate::components::seam(frame, divider);
        (roster, Some(detail))
    } else {
        (body, None)
    };
    let has_more = agents
        .catalog
        .as_ref()
        .is_some_and(|catalog| catalog.older.is_some());
    let mixed_providers = agents.catalog_labels.mixed_providers;
    let mut roster_title = String::from(" Tasks");
    if agents.session_scope.is_some() {
        roster_title.push_str(if agents.subtree_scope {
            " · agent + subtree"
        } else {
            " · selected agent"
        });
    }
    if let Some(row) = sessions
        .and_then(|rows| rows.first())
        .filter(|_| !mixed_providers)
    {
        roster_title.push_str(" · ");
        roster_title.push_str(provider(row));
    }
    roster_title.push(' ');
    let matches = agents.roster.counts.filters[agents.filter as usize];
    let folded = matches.saturating_sub(agents.visible.len());
    let roster_panel = panel(roster_title);
    let table_area = roster_panel.inner(roster_area);
    frame.render_widget(roster_panel, roster_area);
    let summary = Rect::new(table_area.x, roster_area.bottom() - 1, table_area.width, 1);
    let folded_note = if folded == 0 {
        String::new()
    } else {
        format!(" · {folded} folded")
    };
    let shown = format!("{} shown{folded_note}", agents.visible.len());
    if agents.editing || !agents.search.is_empty() {
        let count_width = shown.cell_width().saturating_add(2).min(summary.width);
        let [input, count] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(count_width)])
                .areas(summary);
        crate::components::draw_field(
            frame,
            input,
            "/",
            &agents.search,
            "Search sessions",
            agents.editing,
        );
        frame.render_widget(
            Paragraph::new(shown).right_aligned().style(theme::muted()),
            count,
        );
    } else {
        frame.render_widget(
            Paragraph::new(format!("{shown} · recorded states")).style(theme::muted()),
            summary,
        );
    }
    let show_provider = mixed_providers;
    // In a narrow mixed-provider list, identity wins over recency. The exact
    // update time remains available in the task inspector.
    let show_updated = !mixed_providers || table_area.width >= 72;
    let fixed_width =
        14 + if show_provider {
            AGENT_COLUMN_WIDTH + 1
        } else {
            0
        } + if show_updated { 9 } else { 0 };
    let task_width = table_area.width.saturating_sub(fixed_width);
    let roster = &agents.roster;
    let selected_display = if agents.show_more_selected && has_more {
        roster.rows.len().checked_sub(1)
    } else {
        agents
            .selection
            .selected()
            .and_then(|i| roster.task_rows.get(i).copied())
    };
    // The single header row is also the origin for pointer targets.
    let range = window(
        roster,
        agents.display_offset,
        selected_display.filter(|_| !agents.wheel_scrolling),
        table_area.height.saturating_sub(1),
    );
    let start = range.start;
    let row_limit = range.end;
    pointer.set_roster(table_area);
    let mut selection = TableState::default()
        .with_selected(
            selected_display
                .filter(|index| range.contains(index))
                .map(|index| index - start),
        )
        .with_offset(
            agents
                .display_offset
                .saturating_sub(start)
                .min(range.len().saturating_sub(1)),
        );
    let rows = roster.rows[range].iter().map(|display| match display {
        DisplayRow::Group(label) => Row::new([
            roster_cell(label, task_width),
            String::new(),
            String::new(),
            String::new(),
        ])
        .style(theme::muted().add_modifier(Modifier::BOLD)),
        DisplayRow::More => Row::new(["  Show more · Enter / ]", "", ""]).style(label_style()),
        DisplayRow::Task { position, .. } => {
            let item = &agents.visible[*position];
            let row = &sessions.expect("visible tasks have a catalog")[item.index];
            task_row(agents, row, item, task_width, show_provider, show_updated)
        }
    });
    let mut widths = vec![Constraint::Fill(1)];
    let mut headings = vec![" Task"];
    if show_provider {
        widths.push(Constraint::Length(AGENT_COLUMN_WIDTH));
        headings.push("Agent");
    }
    widths.push(Constraint::Length(11));
    headings.push("Last state");
    if show_updated {
        widths.push(Constraint::Length(8));
        headings.push("Updated↓");
    }
    frame.render_stateful_widget(
        Table::new(rows, widths)
            .header(Row::new(headings).style(theme::muted()))
            .column_spacing(1)
            .highlight_spacing(if selected_display.is_some() {
                HighlightSpacing::Always
            } else {
                HighlightSpacing::Never
            })
            .highlight_symbol(if agents.editing { "· " } else { "› " })
            .row_highlight_style(if agents.editing {
                theme::muted()
            } else {
                crate::components::rich_selection()
            }),
        table_area,
        &mut selection,
    );
    agents.display_offset = start + selection.offset();
    let mut y = table_area.y + 1;
    for display in &roster.rows[agents.display_offset..row_limit] {
        let height = display.height().min(table_area.bottom().saturating_sub(y));
        if height == 0 {
            break;
        }
        let area = Rect::new(table_area.x, y, table_area.width, height);
        match display {
            DisplayRow::Task { position, .. } => {
                pointer.add(area, Target::Task(*position));
                let row = &agents.visible[*position];
                if row.has_children {
                    let x = area.x
                        + 2 * (row.depth.min(4) as u16 + u16::from(selected_display.is_some()));
                    pointer.add(Rect::new(x, y, 1, 1), Target::ToggleChildren(*position));
                }
            }
            DisplayRow::More => pointer.add(area, Target::Key(keymap::OLDER)),
            DisplayRow::Group(_) => {}
        }
        y += height;
    }
    let empty_state = agents.visible.is_empty().then(|| match sessions {
        None if pending => "Loading session evidence…",
        None => "Session history unavailable · R retry",
        Some([]) => "No sessions collected yet · R refresh",
        Some(_) if agents.editing && !agents.search.is_empty() => {
            "No sessions match this search · edit or Enter to keep"
        }
        Some(_) if !agents.search.is_empty() => "No sessions match this search · Esc clears search",
        Some(_) if agents.failed_runs_only => {
            "No matching failed/interrupted runs on this page · E clears the run filter"
        }
        Some(_)
            if agents.time_scope == TimeScope::Today
                && agents.filter == Filter::All
                && agents.session_scope.is_none() =>
        {
            "No sessions updated today on this page · O History"
        }
        Some(_) => "No sessions match these filters on this page · A reset",
    });
    if let Some(empty) = empty_state {
        let (subject, explanation) = empty.split_once(" · ").unwrap_or((empty, ""));
        let title_style = if sessions.is_none() && !pending {
            theme::foreground(theme::palette().error).add_modifier(Modifier::BOLD)
        } else {
            heading_style()
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(subject, title_style),
                Line::styled(explanation, theme::muted()),
            ])
            .wrap(Wrap { trim: false }),
            Rect::new(
                table_area.x + 1,
                table_area.y + 2,
                table_area.width.saturating_sub(2),
                table_area.height.saturating_sub(2),
            ),
        );
        if has_more && table_area.height > 4 {
            let older = Span::styled("] Older page", label_style());
            let line = Rect::new(table_area.x, table_area.y + 4, table_area.width, 1);
            pointer.span(line, line.x + 1, &older, Target::Key(keymap::OLDER));
            frame.render_widget(
                Paragraph::new(Line::from(vec![Span::raw(" "), older])),
                line,
            );
        }
    }
    if let Some(detail_area) = detail_area {
        let detail_session = (!agents.show_more_selected)
            .then(|| agents.current())
            .flatten();
        let detail_empty = empty_state.map(|state| match sessions {
            None if pending => "Session history is loading.",
            None => "Session history is unavailable. Retry the history read.",
            Some([]) => "No sessions have been collected yet.",
            Some(_) if !agents.search.is_empty() => "No tasks match this search.",
            Some(_) => state,
        });
        if detail_session.is_some() {
            pointer.add(detail_area, Target::Key(KeyCode::Enter));
        } else if agents.show_more_selected {
            pointer.add(detail_area, Target::Key(keymap::OLDER));
        }
        draw_task_detail(
            frame,
            detail_area,
            detail_session,
            detail_empty,
            agents.show_more_selected,
            &agents.catalog_labels,
            pointer,
        );
    }
    let loaded = agents
        .catalog
        .as_ref()
        .map_or(0, |catalog| catalog.sessions.len());
    let mut scope = if agents.paused {
        "Paused · p resume".to_owned()
    } else if pending {
        "Loading session evidence…".to_owned()
    } else {
        format!(
            "{} · {loaded} loaded{}",
            time_label(agents.time_scope),
            if has_more { " · more available" } else { "" }
        )
    };
    if agents.session_scope.is_some() {
        scope.push_str(if agents.subtree_scope {
            " · agent + subtree"
        } else {
            " · selected agent"
        });
        if agents.subtree_unsupported > 0 || agents.subtree_outside_page > 0 {
            scope.push_str(" · partial relationships · ? details");
        }
    }
    if agents.failed_runs_only {
        scope.push_str(" · failed/interrupted runs");
    }
    // The first notice line is a concise, typed collection summary. The full
    // notice and scope provenance remain available in the scrollable help.
    let status_line = message.map_or(scope, |message| {
        let brief = visible_text(message.lines().next().unwrap_or(message));
        let brief = if agents.paused {
            format!("Paused · p resume · {brief}")
        } else if pending {
            format!("Refreshing… · {brief}")
        } else {
            brief
        };
        format!(
            "{} · ? details",
            roster_cell(&brief, area.width.saturating_sub(13))
        )
    });
    let compact_hints = [
        (keymap::key_label(keymap::id::PROMPTS), "Prompt history"),
        (
            keymap::key_label(keymap::id::RECORDED_FAILURES),
            keymap::RECORDED_FAILURES_LABEL,
        ),
        (keymap::key_label(keymap::id::INSPECT), "inspect"),
        if agents
            .current()
            .and_then(super::locatable_request)
            .is_some()
        {
            (
                keymap::key_label(keymap::id::ROSTER_LOCATE),
                "locate terminal",
            )
        } else {
            (keymap::key_label(keymap::id::SEARCH), "search")
        },
        (keymap::key_label(keymap::id::HELP), "help"),
    ];
    let hints: &[(&str, &str)] = if agents.editing {
        &[("Enter / Esc", "keep search"), ("Backspace", "edit")]
    } else if !show_task_detail && agents.current().is_some() {
        if agents.search.is_empty() {
            &compact_hints
        } else {
            &[
                (keymap::key_label(keymap::id::PROMPTS), "Prompt history"),
                (
                    keymap::key_label(keymap::id::RECORDED_FAILURES),
                    keymap::RECORDED_FAILURES_LABEL,
                ),
                (keymap::key_label(keymap::id::BACK), "clear search"),
                (keymap::key_label(keymap::id::INSPECT), "inspect"),
                (keymap::key_label(keymap::id::HELP), "help"),
            ]
        }
    } else if agents
        .current()
        .and_then(super::locatable_request)
        .is_some()
    {
        &[
            (keymap::key_label(keymap::id::INSPECT), "inspect"),
            (
                keymap::key_label(keymap::id::ROSTER_LOCATE),
                "locate terminal",
            ),
            (keymap::key_label(keymap::id::SEARCH), "search"),
            (keymap::key_label(keymap::id::HELP), "help"),
        ]
    } else if !agents.search.is_empty() {
        &[
            (keymap::key_label(keymap::id::INSPECT), "inspect"),
            (keymap::key_label(keymap::id::SEARCH), "edit"),
            (keymap::key_label(keymap::id::BACK), "clear search"),
            (keymap::key_label(keymap::id::RESET), "reset all"),
        ]
    } else {
        &[
            ("↑↓", "select"),
            (keymap::key_label(keymap::id::INSPECT), "inspect"),
            (keymap::key_label(keymap::id::SEARCH), "search"),
            (
                keymap::key_label(keymap::id::SESSION_PERMISSIONS),
                "permissions",
            ),
            (
                keymap::key_label_matching(keymap::id::PALETTE, ":")
                    .unwrap_or_else(|| keymap::key_label(keymap::id::PALETTE)),
                "commands",
            ),
            (keymap::key_label(keymap::id::HELP), "help"),
        ]
    };
    let hint_area = Rect::new(footer.x, footer.y + 1, footer.width, 1);
    let hints = crate::components::hints(hint_area, hints, |index, hit| {
        let key = match hints[index].0 {
            "P" => KeyCode::Char('P'),
            "N" => KeyCode::Char(keymap::RECORDED_FAILURES_KEY),
            _ => return,
        };
        pointer.add(hit, Target::Key(key));
    });
    frame.render_widget(
        Paragraph::new(vec![
            Line::styled(roster_cell(&status_line, area.width), theme::muted()),
            hints,
        ]),
        footer,
    );
}

fn task_row(
    agents: &AgentList,
    row: &RecordedSession,
    item: &AgentRow,
    task_width: u16,
    show_provider: bool,
    show_updated: bool,
) -> Row<'static> {
    let marker = if item.has_children {
        if agents.collapsed.contains(&session_key(row)) {
            "▸"
        } else {
            "▾"
        }
    } else {
        " "
    };
    let indent = "  ".repeat(item.depth.min(4));
    let name = visible_text(&agents.catalog_labels.session_name(row));
    let text = format!("{indent}{marker} {name}");
    let title = vec![Line::styled(
        roster_cell(&text, task_width.min(TASK_TITLE_CELLS)),
        heading_style(),
    )];
    let height = title.len() as u16;
    let mut cells = vec![Text::from(title)];
    if show_provider {
        cells.push(Text::styled(
            roster_cell(provider(row), AGENT_COLUMN_WIDTH),
            theme::muted(),
        ));
    }
    cells.push(match status(row) {
        RosterStatus::Badge(label) => {
            let mark = match label {
                "Approval" | "Input" | "Request" | "Blocked" | "Waiting" => "!",
                "Failed" | "Interrupt" => "×",
                "Working" => "●",
                "Ready" => "◇",
                _ => "·",
            };
            let style = if matches!(label, "Ready" | "Inactive") {
                theme::muted()
            } else {
                status_style(row)
            };
            Text::styled(format!("{mark} {label}"), style)
        }
        RosterStatus::LastReported(label) => Text::styled(format!("  {label}"), theme::muted()),
        RosterStatus::NoSummary => Text::styled("  —", theme::muted()),
    });
    if show_updated {
        cells.push(
            Text::styled(roster_cell(&age(row.updated_at_unix_ns), 8), theme::muted())
                .right_aligned(),
        );
    }
    Row::new(cells)
        .height(height)
        .style(surface(theme::palette().surface))
}

fn preview_lines(text: &str, width: u16, limit: usize) -> Vec<String> {
    let mut lines = theme::wrap_cells(text, usize::from(width));
    if lines.len() > limit {
        lines.truncate(limit);
        if let Some(last) = lines.last_mut() {
            *last = roster_cell(&format!("{last}…"), width);
        }
    }
    lines
}

fn short_path(path: &str, width: u16) -> String {
    let path = visible_text(path);
    if path.cell_width() <= width {
        return path;
    }
    let mut tail = String::new();
    for part in path.split('/').rev() {
        let next = if tail.is_empty() {
            part.to_owned()
        } else {
            format!("{part}/{tail}")
        };
        if next.cell_width() + 2 > width {
            break;
        }
        tail = next;
    }
    if tail.is_empty() {
        roster_cell(&path, width)
    } else {
        format!("…/{tail}")
    }
}

/// E01 semantics for the optional selected-task fields: absent evidence and
/// unreported evidence are different, and neither renders a placeholder.
fn pending_request_value(session: &RecordedSession) -> SummaryValue<&RequestEntry> {
    match session
        .pending_requests
        .iter()
        .max_by_key(|request| request.timestamp)
    {
        Some(request) => SummaryValue::Known(request),
        None if session.pending_status_known => SummaryValue::Absent,
        None => SummaryValue::Unknown,
    }
}

fn pending_coverage_reason(pending: &SummaryValue<&RequestEntry>) -> Option<CoverageReason> {
    matches!(pending, SummaryValue::Unknown).then_some(CoverageReason::PendingStatusUnknown)
}

fn pending_request_detail(
    session: &RecordedSession,
    pending: &SummaryValue<&RequestEntry>,
) -> Option<String> {
    let request = pending.known()?;
    let mut labels = vec![request_label(request)];
    if session.pending_requests.len() > 1 {
        labels.push(format!("{} open", session.pending_requests.len()));
    }
    if request.owner.worker.is_some() && request.owner.worker != session.worker_id {
        labels.push(fallback_name(
            legacy_provider_label(&request.owner.source),
            true,
        ));
    }
    Some(labels.join(" · "))
}

fn next_request_action(request: &RequestEntry) -> String {
    let label = request_label(request);
    let action = home::request_action(request);
    if action != label {
        return action;
    }
    match label.as_str() {
        "Input requested" => "Respond to input request".into(),
        _ => "Inspect open request".into(),
    }
}

/// One next action from the existing status classification, never a new
/// lifecycle verdict. A key hint appears only when that key opens the action.
fn selected_next_action(
    session: &RecordedSession,
    pending: &SummaryValue<&RequestEntry>,
) -> (String, Option<&'static str>) {
    if let Some(request) = pending.known() {
        return (next_request_action(request), None);
    }
    if !session.worker_failures.is_empty() || session.worker_failures_truncated {
        return ("Inspect failure evidence".into(), Some("s"));
    }
    match status(session) {
        RosterStatus::Badge("Failed" | "Interrupt" | "Blocked") => {
            ("Inspect failure evidence".into(), Some("s"))
        }
        RosterStatus::LastReported("Running") => {
            ("Open session to verify current activity".into(), Some("s"))
        }
        RosterStatus::LastReported(_) => ("Refresh history or inspect evidence".into(), None),
        RosterStatus::Badge("Working") => ("Monitor session activity".into(), Some("s")),
        RosterStatus::Badge("Ready") => ("Review completed work".into(), Some("s")),
        RosterStatus::Badge("Approval" | "Input" | "Request") => {
            ("Inspect open request".into(), None)
        }
        RosterStatus::Badge("Waiting" | "Paused" | "Cancelled" | "Inactive") => {
            ("Inspect session activity".into(), Some("s"))
        }
        RosterStatus::Badge(_) => ("Inspect session details".into(), None),
        RosterStatus::NoSummary => ("Inspect session details".into(), None),
    }
}

fn permission_value(session: &RecordedSession) -> SummaryValue<&str> {
    let Some(context) = session.native_context.as_deref() else {
        return SummaryValue::Unknown;
    };
    match context.recent_permission.as_deref().map(str::trim) {
        Some(value) if !value.is_empty() => SummaryValue::Known(value),
        Some(_) | None => SummaryValue::Absent,
    }
}

fn activity_value(session: &RecordedSession) -> SummaryValue<&str> {
    let Some(context) = session.native_context.as_deref() else {
        return SummaryValue::Unknown;
    };
    match context.last_activity.as_deref().map(str::trim) {
        Some(value) if !value.is_empty() => SummaryValue::Known(value),
        Some(_) | None => SummaryValue::Absent,
    }
}

/// Replaceable shell split hook: task J's outcome Review inspector can replace
/// this call without touching the Agents list or its selection state.
pub(super) fn draw_selected_detail(
    frame: &mut Frame,
    area: Rect,
    session: Option<&RecordedSession>,
    empty_state: Option<&str>,
    show_more: bool,
    labels: &CatalogLabels,
    pointer: &mut Pointer,
) {
    draw_task_detail(
        frame,
        area,
        session,
        empty_state,
        show_more,
        labels,
        pointer,
    );
}

fn draw_task_detail(
    frame: &mut Frame,
    area: Rect,
    session: Option<&RecordedSession>,
    empty_state: Option<&str>,
    show_more: bool,
    labels: &CatalogLabels,
    pointer: &mut Pointer,
) {
    let Some(session) = session else {
        let text = if show_more {
            "Older sessions are available. Press Enter to load the next page."
        } else {
            empty_state.unwrap_or("Choose a task to see its details.")
        };
        frame.render_widget(
            Paragraph::new(text)
                .centered()
                .wrap(Wrap { trim: false })
                .block(panel(if show_more {
                    "Older tasks"
                } else {
                    "Task details"
                })),
            area,
        );
        return;
    };

    let block = panel(" Selected task ");
    let inner = block.inner(area).inner(ratatui::layout::Margin::new(1, 0));
    frame.render_widget(block, area);
    let [summary, actions] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(5)]).areas(inner);
    let session_name = labels.session_name(session);
    let title = visible_text(&session_name);
    let mut lines = preview_lines(&title, summary.width, 2)
        .into_iter()
        .map(|line| {
            Line::styled(
                line,
                theme::foreground(theme::palette().text).add_modifier(Modifier::BOLD),
            )
        })
        .collect::<Vec<_>>();
    let provider_label = Span::styled(
        roster_cell(provider(session), summary.width),
        theme::muted(),
    );
    let state = match status(session) {
        RosterStatus::Badge(label) => Some(Span::styled(label, status_style(session))),
        RosterStatus::LastReported(label) => Some(Span::styled(
            format!("Last reported: {label}"),
            theme::muted(),
        )),
        RosterStatus::NoSummary => None,
    };
    let separator = Span::styled("  ·  ", theme::muted());
    match state {
        Some(state)
            if state.width() + separator.width() + provider_label.width()
                <= usize::from(summary.width) =>
        {
            lines.push(Line::from(vec![state, separator, provider_label]));
        }
        Some(state) => lines.extend([Line::from(state), Line::from(provider_label)]),
        None => lines.push(Line::from(provider_label)),
    }
    if session.project_origin.is_some() {
        let budget = summary.width.saturating_sub(8);
        lines.push(Line::from(vec![
            Span::styled("Project ", theme::muted()),
            Span::raw(short_path(project(session), budget)),
        ]));
    }
    if session.updated_at_unix_ns != 0 {
        lines.push(Line::styled(
            roster_cell(
                &format!("Updated {}", age(session.updated_at_unix_ns)),
                summary.width,
            ),
            theme::muted(),
        ));
    }
    let pending = pending_request_value(session);
    if let Some(reason) = pending_coverage_reason(&pending) {
        let note = match reason {
            CoverageReason::PendingStatusUnknown => "Request history incomplete",
            CoverageReason::EarlierObservationsOmitted => "Earlier observations omitted",
            CoverageReason::CollectionLimitReached => "Evidence collection truncated",
        };
        lines.push(Line::styled(
            roster_cell(note, summary.width),
            theme::muted(),
        ));
    }
    let attention = pending_request_detail(session, &pending);
    let outcome = if attention.is_none()
        || session.state.as_deref() == Some("failed")
        || !session.worker_failures.is_empty()
    {
        outcome_context(session).filter(|detail| !detail.trim().is_empty())
    } else {
        None
    };
    for detail in attention.into_iter().chain(outcome) {
        lines.extend(
            preview_lines(&visible_text(&detail), summary.width, 2)
                .into_iter()
                .map(|line| Line::styled(line, status_style(session))),
        );
    }
    let (action, key) = selected_next_action(session, &pending);
    let action = visible_text(&action);
    let key = key.map(|key| format!(" · {key}")).unwrap_or_default();
    lines.extend(
        preview_lines(&format!("Next  {action}{key}"), summary.width, 2)
            .into_iter()
            .map(Line::from),
    );
    if let Some(permission) = permission_value(session).known() {
        if usize::from(summary.height).saturating_sub(lines.len()) >= 4 {
            lines.push(Line::from(""));
        }
        lines.push(Line::styled("Recorded permissions", theme::muted()));
        let limit = usize::from(summary.height)
            .saturating_sub(lines.len())
            .clamp(1, 2);
        lines.extend(
            preview_lines(&visible_text(permission), summary.width, limit)
                .into_iter()
                .map(Line::from),
        );
    }
    if let Some(activity) = activity_value(session).known() {
        let remaining = usize::from(summary.height).saturating_sub(lines.len());
        if remaining >= 2 {
            lines.push(Line::styled("Recent activity", theme::muted()));
            lines.extend(
                preview_lines(
                    &visible_text(activity),
                    summary.width,
                    remaining.saturating_sub(1).min(2),
                )
                .into_iter()
                .map(Line::from),
            );
        }
    }
    if let Some(delay) = provider_failure(session).and_then(|failure| failure.reported_delay())
        && usize::from(summary.height).saturating_sub(lines.len()) >= 2
    {
        lines.extend(
            preview_lines(&delay, summary.width, 2)
                .into_iter()
                .map(Line::from),
        );
    }
    if let Some(context) = session.native_context.as_deref() {
        let title_text = session_name.as_ref().trim();
        let agent = context.agent_name.as_deref().filter(|name| {
            let name = name.trim();
            usable_name(session, name) && name != provider(session) && name != title_text
        });
        if let Some(agent) = agent
            && usize::from(summary.height).saturating_sub(lines.len()) >= 1
        {
            let mut label = format!("Agent {}", agent.trim());
            if let Some(role) = context.agent_role.as_deref().filter(|role| {
                let role = role.trim();
                usable_name(session, role) && role != provider(session) && role != agent.trim()
            }) {
                label.push_str(&format!(" · {}", role.trim()));
            }
            lines.push(Line::styled(
                roster_cell(&label, summary.width),
                theme::muted(),
            ));
        }
    }
    frame.render_widget(Paragraph::new(lines), summary);
    for (offset, key) in [(2, 'P'), (3, keymap::RECORDED_FAILURES_KEY)] {
        pointer.add(
            Rect::new(actions.x, actions.y + offset, actions.width, 1),
            Target::Key(KeyCode::Char(key)),
        );
    }
    frame.render_widget(
        Paragraph::new(vec![
            action_hint(
                keymap::key_label(keymap::id::SESSION_PERMISSIONS),
                "Permission history",
            ),
            action_hint(keymap::key_label(keymap::id::INSPECT), "Session details"),
            action_hint(keymap::key_label(keymap::id::PROMPTS), "Prompt history"),
            action_hint(
                keymap::key_label(keymap::id::RECORDED_FAILURES),
                keymap::RECORDED_FAILURES_LABEL,
            ),
            if super::locatable_request(session).is_some() {
                action_hint(
                    keymap::key_label(keymap::id::ROSTER_LOCATE),
                    "Locate terminal",
                )
            } else {
                action_hint(
                    keymap::key_label(keymap::id::SESSION_ACTIVITY),
                    "Session activity",
                )
            },
        ]),
        actions,
    );
}

fn action_hint(key: &str, label: &str) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{key:<7}"), crate::components::key()),
        Span::styled(label.to_owned(), theme::foreground(theme::palette().text)),
    ])
}
