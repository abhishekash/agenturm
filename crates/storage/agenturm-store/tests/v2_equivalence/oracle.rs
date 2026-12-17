//! Reusable cross-store semantic comparison for public Agenturm store APIs.
//!
//! Comparisons canonicalize only explicitly configured fixture-local paths
//! and separately issued read-snapshot tokens. Every other field, including
//! ordering, coverage, identity, pagination, revisions and access denials, is
//! compared as-is. Mismatch diagnostics identify only a structural location
//! and a content-free reason; they never echo row payloads.

use agenturm_kernel::retained_history::{HistoryProjection, UsageHistoryPage, UsageHistoryQuery};
use agenturm_kernel::{ExtensionId, ObservationPage, ObservationQuery, ReadSnapshot};
use agenturm_store::request_index_page::{RequestPage, RequestPageRow, RequestQuery};
use agenturm_store::{
    CommitOutcome, ContentGrant, ContentGrantScope, ContentKind, SessionPage, SessionPosition,
    SessionQuery, SessionSummary, Store, StoreError,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Display, Formatter};

const MAX_SURFACE_PAGES: usize = 1_000;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Mismatch {
    pub location: String,
    pub detail: String,
}

impl Mismatch {
    pub fn new(location: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            location: location.into(),
            detail: detail.into(),
        }
    }
}

impl Display for Mismatch {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}: {}", self.location, self.detail)
    }
}

impl std::error::Error for Mismatch {}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Side {
    Left,
    Right,
}

impl Side {
    fn index(self) -> usize {
        match self {
            Self::Left => 0,
            Self::Right => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    Invalid,
    RequestConflict,
    StaleCursor,
    StaleContentGrant,
    SnapshotReplaced,
    ExpiredHistorySnapshot,
    EventConflict,
    WriterLease,
    Other,
}

pub fn error_kind(error: &StoreError) -> ErrorKind {
    match error {
        StoreError::Invalid(_) => ErrorKind::Invalid,
        StoreError::RequestConflict => ErrorKind::RequestConflict,
        StoreError::StaleCursor => ErrorKind::StaleCursor,
        StoreError::StaleContentGrant => ErrorKind::StaleContentGrant,
        StoreError::SnapshotReplaced => ErrorKind::SnapshotReplaced,
        StoreError::ExpiredHistorySnapshot { .. } => ErrorKind::ExpiredHistorySnapshot,
        StoreError::EventConflict { .. } => ErrorKind::EventConflict,
        StoreError::WriterLease(_) => ErrorKind::WriterLease,
        _ => ErrorKind::Other,
    }
}

#[derive(Clone, Debug, Default)]
pub struct Normalization {
    fixture_paths: [Vec<String>; 2],
    snapshots: [BTreeMap<String, String>; 2],
}

impl Normalization {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_fixture_paths(left_root: impl Into<String>, right_root: impl Into<String>) -> Self {
        let mut normalization = Self::new();
        normalization.add_fixture_path(Side::Left, left_root);
        normalization.add_fixture_path(Side::Right, right_root);
        normalization
    }

    pub fn add_fixture_path(&mut self, side: Side, root: impl Into<String>) {
        let root = root.into();
        if root.is_empty() {
            return;
        }
        let roots = &mut self.fixture_paths[side.index()];
        if !roots.contains(&root) {
            roots.push(root);
        }
    }

    pub fn bind_snapshot(
        &mut self,
        side: Side,
        snapshot: ReadSnapshot,
        label: &str,
    ) -> Result<(), Mismatch> {
        let raw = snapshot.to_string();
        let snapshots = &mut self.snapshots[side.index()];
        if let Some(existing) = snapshots.get(&raw) {
            if existing != label {
                return Err(Mismatch::new(
                    "snapshot.binding",
                    "snapshot token was already bound to a different logical step",
                ));
            }
        } else {
            snapshots.insert(raw, label.to_owned());
        }
        Ok(())
    }

    pub fn bind_snapshot_pair(
        &mut self,
        left: ReadSnapshot,
        right: ReadSnapshot,
        label: &str,
    ) -> Result<(), Mismatch> {
        self.bind_snapshot(Side::Left, left, label)?;
        self.bind_snapshot(Side::Right, right, label)
    }

    pub fn require_snapshot(
        &self,
        side: Side,
        snapshot: ReadSnapshot,
        expected_label: &str,
        location: &str,
    ) -> Result<(), Mismatch> {
        let raw = snapshot.to_string();
        match self.snapshots[side.index()].get(&raw) {
            Some(label) if label == expected_label => Ok(()),
            Some(_) => Err(Mismatch::new(
                location,
                "snapshot token does not match the expected logical step",
            )),
            None => Err(Mismatch::new(
                location,
                "snapshot token was not issued for this side",
            )),
        }
    }

    pub fn canonicalize(
        &self,
        side: Side,
        value: &Value,
        location: &str,
    ) -> Result<Value, Mismatch> {
        match value {
            Value::Null | Value::Bool(_) | Value::Number(_) => Ok(value.clone()),
            Value::String(text) => Ok(Value::String(self.normalize_string(side, text))),
            Value::Array(items) => {
                let mut output = Vec::with_capacity(items.len());
                for (index, item) in items.iter().enumerate() {
                    let child = format!("{location}[{index}]");
                    output.push(self.canonicalize(side, item, &child)?);
                }
                Ok(Value::Array(output))
            }
            Value::Object(map) => {
                let mut output = serde_json::Map::new();
                for (key, item) in map {
                    let child = if location.is_empty() {
                        key.clone()
                    } else {
                        format!("{location}.{key}")
                    };
                    if (key == "snapshot_id" || key == "minimum_snapshot_id") && !item.is_null() {
                        let snapshot: ReadSnapshot =
                            serde_json::from_value(item.clone()).map_err(|_| {
                                Mismatch::new(child.clone(), "snapshot token is malformed")
                            })?;
                        let raw = snapshot.to_string();
                        let label = self.snapshots[side.index()].get(&raw).ok_or_else(|| {
                            Mismatch::new(
                                child.clone(),
                                "snapshot token was not issued for this side",
                            )
                        })?;
                        output.insert(key.clone(), Value::String(format!("snapshot:{label}")));
                    } else {
                        output.insert(key.clone(), self.canonicalize(side, item, &child)?);
                    }
                }
                Ok(Value::Object(output))
            }
        }
    }

    fn normalize_string(&self, side: Side, text: &str) -> String {
        let mut normalized = text.to_owned();
        let mut roots: Vec<&str> = self.fixture_paths[side.index()]
            .iter()
            .map(String::as_str)
            .collect();
        roots.sort_by_key(|root| std::cmp::Reverse(root.len()));
        for root in roots {
            if !root.is_empty() && normalized.contains(root) {
                normalized = normalized.replace(root, "<fixture>");
            }
        }
        normalized
    }
}

pub fn capture_serialized<T: Serialize>(
    side: Side,
    normalization: &Normalization,
    location: &str,
    value: &T,
) -> Result<Value, Mismatch> {
    let raw = serde_json::to_value(value)
        .map_err(|_| Mismatch::new(location, "value could not be serialized"))?;
    normalization.canonicalize(side, &raw, location)
}

#[allow(dead_code)]
pub fn capture_result<T: Serialize>(
    side: Side,
    normalization: &Normalization,
    location: &str,
    result: Result<T, StoreError>,
) -> Result<Value, Mismatch> {
    match result {
        Ok(value) => capture_serialized(side, normalization, location, &value),
        Err(error) => {
            let raw = json!({"error": error_kind(&error)});
            normalization.canonicalize(side, &raw, location)
        }
    }
}

pub fn compare_values(location: &str, left: &Value, right: &Value) -> Result<(), Mismatch> {
    match (left, right) {
        (Value::Array(left_items), Value::Array(right_items)) => {
            if left_items.len() != right_items.len() {
                return Err(Mismatch::new(
                    location,
                    format!(
                        "list length differs: left {}, right {}",
                        left_items.len(),
                        right_items.len()
                    ),
                ));
            }
            for (index, (left_item, right_item)) in
                left_items.iter().zip(right_items.iter()).enumerate()
            {
                compare_values(&format!("{location}[{index}]"), left_item, right_item)?;
            }
            Ok(())
        }
        (Value::Object(left_map), Value::Object(right_map)) => {
            for (key, left_item) in left_map {
                let child = join_key(location, key);
                let Some(right_item) = right_map.get(key) else {
                    return Err(Mismatch::new(child, "field missing on right"));
                };
                compare_values(&child, left_item, right_item)?;
            }
            for key in right_map.keys() {
                if !left_map.contains_key(key) {
                    return Err(Mismatch::new(
                        join_key(location, key),
                        "field missing on left",
                    ));
                }
            }
            Ok(())
        }
        _ => {
            if left == right {
                Ok(())
            } else {
                let detail = if value_kind(left) == value_kind(right) {
                    "value differs"
                } else {
                    "value kind differs"
                };
                Err(Mismatch::new(location, detail))
            }
        }
    }
}

pub fn compare_serialized<T: Serialize>(
    location: &str,
    left: &T,
    right: &T,
    normalization: &Normalization,
) -> Result<(), Mismatch> {
    let left_raw = serde_json::to_value(left)
        .map_err(|_| Mismatch::new(location, "left value could not be serialized"))?;
    let right_raw = serde_json::to_value(right)
        .map_err(|_| Mismatch::new(location, "right value could not be serialized"))?;
    let left_value = normalization.canonicalize(Side::Left, &left_raw, location)?;
    let right_value = normalization.canonicalize(Side::Right, &right_raw, location)?;
    compare_values(location, &left_value, &right_value)
}

pub type CapturedSurface = (String, Value);

pub fn compare_surfaces(
    left: &[CapturedSurface],
    right: &[CapturedSurface],
) -> Result<(), Mismatch> {
    if left.len() != right.len() {
        return Err(Mismatch::new(
            "surfaces",
            format!(
                "surface count differs: left {}, right {}",
                left.len(),
                right.len()
            ),
        ));
    }
    for (index, ((left_name, left_value), (right_name, right_value))) in
        left.iter().zip(right.iter()).enumerate()
    {
        if left_name != right_name {
            return Err(Mismatch::new(
                format!("surfaces[{index}].name"),
                "surface order or identity differs",
            ));
        }
        compare_values(left_name, left_value, right_value)?;
    }
    Ok(())
}

fn join_key(location: &str, key: &str) -> String {
    if location.is_empty() {
        key.to_owned()
    } else {
        format!("{location}.{key}")
    }
}

fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct SessionPageView {
    pub snapshot_id: ReadSnapshot,
    pub sessions: Vec<SessionSummary>,
    pub next_before: Option<SessionPosition>,
    pub lifecycle_coverage_partial: bool,
}

pub fn session_page_view(page: &SessionPage) -> SessionPageView {
    SessionPageView {
        snapshot_id: page.snapshot_id,
        sessions: page.sessions.clone(),
        next_before: page.next_before.clone(),
        lifecycle_coverage_partial: page.lifecycle_coverage_partial,
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct RequestPageView {
    pub snapshot_id: ReadSnapshot,
    pub pending: Vec<RequestPageRow>,
    pub partial: bool,
    pub has_next: bool,
}

pub fn request_page_view(page: &RequestPage) -> RequestPageView {
    RequestPageView {
        snapshot_id: page.snapshot_id,
        pending: page.pending.clone(),
        partial: page.partial,
        has_next: page.next.is_some(),
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct GrantSummary {
    pub present: bool,
    pub epoch: Option<i64>,
    pub source_id: ExtensionId,
    pub kind: ContentKind,
    pub source_fingerprint: [u8; 32],
}

pub fn grant_summary(scope: &ContentGrantScope, grant: Option<&ContentGrant>) -> GrantSummary {
    GrantSummary {
        present: grant.is_some(),
        epoch: grant.map(ContentGrant::epoch),
        source_id: scope.source_id().clone(),
        kind: scope.kind(),
        source_fingerprint: scope.source_fingerprint(),
    }
}

pub fn compare_grants(
    location: &str,
    left_scope: &ContentGrantScope,
    left: Option<&ContentGrant>,
    right_scope: &ContentGrantScope,
    right: Option<&ContentGrant>,
) -> Result<(), Mismatch> {
    let left = grant_summary(left_scope, left);
    let right = grant_summary(right_scope, right);
    compare_serialized(location, &left, &right, &Normalization::new())
}

#[derive(Clone, Debug, Serialize)]
pub struct CommitOutcomeView {
    pub committed: bool,
    pub inserted: Option<usize>,
    pub replay: bool,
}

pub fn commit_outcome_view(outcome: &CommitOutcome) -> CommitOutcomeView {
    match outcome {
        CommitOutcome::Committed { inserted } => CommitOutcomeView {
            committed: true,
            inserted: Some(*inserted),
            replay: false,
        },
        CommitOutcome::Replay => CommitOutcomeView {
            committed: false,
            inserted: None,
            replay: true,
        },
    }
}

#[derive(Clone, Debug, Default)]
pub struct ObservationScopePlan {
    pub harness_id: Option<String>,
    pub session_id: Option<String>,
    pub allowed_sources: Option<BTreeSet<ExtensionId>>,
}

#[derive(Clone, Debug, Default)]
pub struct SessionScopePlan {
    pub harness_id: Option<String>,
    pub allowed_sources: Option<BTreeSet<ExtensionId>>,
    pub include_roster: bool,
}

#[derive(Clone, Debug, Default)]
pub struct WorkerSessionScopePlan {
    pub harness_id: String,
    pub session_id: String,
    pub worker_id: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct WorkerTurnScopePlan {
    pub harness_id: String,
    pub session_id: String,
    pub turn_id: String,
    pub worker_id: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct TurnScopePlan {
    pub harness_id: String,
    pub session_id: String,
    pub turn_id: String,
}

#[derive(Clone, Debug)]
pub struct ProjectionScopePlan {
    pub projection: HistoryProjection,
    pub harness_id: Option<String>,
    pub session_id: Option<String>,
    pub turn_id: Option<String>,
    pub worker_filter: Option<Option<String>>,
    pub allowed_sources: Option<BTreeSet<ExtensionId>>,
}

#[derive(Clone, Debug, Default)]
pub struct UsageScopePlan {
    pub source_id: Option<ExtensionId>,
    pub session_id: Option<String>,
    pub allowed_sources: Option<BTreeSet<ExtensionId>>,
    pub end_unix_ns: u64,
}

#[derive(Clone, Debug, Default)]
pub struct RequestScopePlan {
    pub source_id: Option<ExtensionId>,
    pub session_id: Option<String>,
    pub allowed_sources: Option<BTreeSet<ExtensionId>>,
}

#[derive(Clone, Debug, Default)]
pub struct EquivalencePlan {
    pub limits: Vec<usize>,
    pub include_roster_preview: bool,
    pub observations: Vec<ObservationScopePlan>,
    pub sessions: Vec<SessionScopePlan>,
    pub worker_sessions: Vec<WorkerSessionScopePlan>,
    pub worker_turns: Vec<WorkerTurnScopePlan>,
    pub turns: Vec<TurnScopePlan>,
    pub projections: Vec<ProjectionScopePlan>,
    pub usage: Vec<UsageScopePlan>,
    pub requests: Vec<RequestScopePlan>,
}

pub trait SemanticReads {
    fn read_observations(
        &self,
        query: &ObservationQuery,
        allowed: Option<&BTreeSet<ExtensionId>>,
    ) -> Result<ObservationPage, StoreError>;
    fn read_sessions(
        &self,
        query: &SessionQuery,
        allowed: Option<&BTreeSet<ExtensionId>>,
    ) -> Result<SessionPage, StoreError>;
    fn read_roster_sessions(&self, query: &SessionQuery) -> Result<SessionPage, StoreError>;
    fn read_roster_preview(&self, limit: usize) -> Result<SessionPage, StoreError>;
    fn read_turn_observations(
        &self,
        query: &ObservationQuery,
        turn_id: &str,
    ) -> Result<ObservationPage, StoreError>;
    fn read_worker_turn_observations(
        &self,
        query: &ObservationQuery,
        turn_id: &str,
        worker_id: Option<&str>,
    ) -> Result<ObservationPage, StoreError>;
    fn read_worker_observations(
        &self,
        query: &ObservationQuery,
        worker_id: Option<&str>,
    ) -> Result<ObservationPage, StoreError>;
    fn read_projected_history(
        &self,
        query: &ObservationQuery,
        projection: &HistoryProjection,
        turn_id: Option<&str>,
        worker_filter: Option<Option<&str>>,
        allowed: Option<&BTreeSet<ExtensionId>>,
    ) -> Result<ObservationPage, StoreError>;
    fn read_usage_history(
        &self,
        query: &UsageHistoryQuery,
        allowed: Option<&BTreeSet<ExtensionId>>,
    ) -> Result<UsageHistoryPage, StoreError>;
    fn read_pending_requests(
        &self,
        query: &RequestQuery,
        allowed: Option<&BTreeSet<ExtensionId>>,
    ) -> Result<Option<RequestPage>, StoreError>;
}

impl SemanticReads for Store {
    fn read_observations(
        &self,
        query: &ObservationQuery,
        allowed: Option<&BTreeSet<ExtensionId>>,
    ) -> Result<ObservationPage, StoreError> {
        match allowed {
            Some(allowed) => self.query_observations_from_sources(query, allowed),
            None => self.query_observations(query),
        }
    }

    fn read_sessions(
        &self,
        query: &SessionQuery,
        allowed: Option<&BTreeSet<ExtensionId>>,
    ) -> Result<SessionPage, StoreError> {
        match allowed {
            Some(allowed) => self.query_sessions_from_sources(query, allowed),
            None => self.query_sessions(query),
        }
    }

    fn read_roster_sessions(&self, query: &SessionQuery) -> Result<SessionPage, StoreError> {
        self.query_roster_sessions(query)
    }

    fn read_roster_preview(&self, limit: usize) -> Result<SessionPage, StoreError> {
        self.session_roster_preview(limit)
    }

    fn read_turn_observations(
        &self,
        query: &ObservationQuery,
        turn_id: &str,
    ) -> Result<ObservationPage, StoreError> {
        self.query_turn_observations(query, turn_id)
    }

    fn read_worker_turn_observations(
        &self,
        query: &ObservationQuery,
        turn_id: &str,
        worker_id: Option<&str>,
    ) -> Result<ObservationPage, StoreError> {
        self.query_worker_turn_observations(query, turn_id, worker_id)
    }

    fn read_worker_observations(
        &self,
        query: &ObservationQuery,
        worker_id: Option<&str>,
    ) -> Result<ObservationPage, StoreError> {
        self.query_worker_observations(query, worker_id)
    }

    fn read_projected_history(
        &self,
        query: &ObservationQuery,
        projection: &HistoryProjection,
        turn_id: Option<&str>,
        worker_filter: Option<Option<&str>>,
        allowed: Option<&BTreeSet<ExtensionId>>,
    ) -> Result<ObservationPage, StoreError> {
        self.query_projected_history(query, projection, turn_id, worker_filter, allowed)
    }

    fn read_usage_history(
        &self,
        query: &UsageHistoryQuery,
        allowed: Option<&BTreeSet<ExtensionId>>,
    ) -> Result<UsageHistoryPage, StoreError> {
        self.query_usage_history(query, allowed)
    }

    fn read_pending_requests(
        &self,
        query: &RequestQuery,
        allowed: Option<&BTreeSet<ExtensionId>>,
    ) -> Result<Option<RequestPage>, StoreError> {
        self.query_pending_requests(query, allowed)
    }
}

fn push_error(
    side: Side,
    normalization: &Normalization,
    captures: &mut Vec<CapturedSurface>,
    name: String,
    error: StoreError,
) -> Result<(), Mismatch> {
    let raw = json!({"error": error_kind(&error)});
    let value = normalization.canonicalize(side, &raw, &name)?;
    captures.push((name, value));
    Ok(())
}

fn check_snapshot(
    side: Side,
    normalization: &Normalization,
    snapshot: ReadSnapshot,
    expected_label: &str,
    name: &str,
) -> Result<(), Mismatch> {
    normalization.require_snapshot(
        side,
        snapshot,
        expected_label,
        &format!("{name}.snapshot_id"),
    )
}

pub fn capture_read_surfaces<R: SemanticReads>(
    reader: &R,
    side: Side,
    normalization: &Normalization,
    expected_snapshot: ReadSnapshot,
    expected_label: &str,
    plan: &EquivalencePlan,
) -> Result<Vec<CapturedSurface>, Mismatch> {
    let mut captures = Vec::new();
    for (scope_index, scope) in plan.observations.iter().enumerate() {
        for &limit in &plan.limits {
            let mut query = ObservationQuery::latest(limit);
            query.harness_id = scope.harness_id.clone();
            query.session_id = scope.session_id.clone();
            query.snapshot_id = Some(expected_snapshot);
            let mut page_index = 0usize;
            loop {
                if page_index >= MAX_SURFACE_PAGES {
                    return Err(Mismatch::new(
                        format!("observations.scope{scope_index}.limit{limit}"),
                        "pagination exceeded safety bound",
                    ));
                }
                let name = format!("observations.scope{scope_index}.limit{limit}.page{page_index}");
                match reader.read_observations(&query, scope.allowed_sources.as_ref()) {
                    Ok(page) => {
                        check_snapshot(
                            side,
                            normalization,
                            page.snapshot_id,
                            expected_label,
                            &name,
                        )?;
                        let value = capture_serialized(side, normalization, &name, &page)?;
                        captures.push((name.clone(), value));
                        if !page.has_more {
                            break;
                        }
                        let Some(position) = page.older_position() else {
                            return Err(Mismatch::new(
                                format!("{name}.has_more"),
                                "page reported more rows without an older cursor",
                            ));
                        };
                        query.before = Some(position);
                        query.snapshot_id = Some(page.snapshot_id);
                        page_index += 1;
                    }
                    Err(error) => {
                        push_error(side, normalization, &mut captures, name, error)?;
                        break;
                    }
                }
            }
        }
    }

    for (scope_index, scope) in plan.sessions.iter().enumerate() {
        for &limit in &plan.limits {
            let mut query = SessionQuery {
                harness_id: scope.harness_id.clone(),
                limit,
                snapshot_id: Some(expected_snapshot),
                before: None,
                session_keys: None,
            };
            let mut page_index = 0usize;
            loop {
                if page_index >= MAX_SURFACE_PAGES {
                    return Err(Mismatch::new(
                        format!("sessions.scope{scope_index}.limit{limit}"),
                        "pagination exceeded safety bound",
                    ));
                }
                let name = format!("sessions.scope{scope_index}.limit{limit}.page{page_index}");
                match reader.read_sessions(&query, scope.allowed_sources.as_ref()) {
                    Ok(page) => {
                        check_snapshot(
                            side,
                            normalization,
                            page.snapshot_id,
                            expected_label,
                            &name,
                        )?;
                        let view = session_page_view(&page);
                        let value = capture_serialized(side, normalization, &name, &view)?;
                        captures.push((name.clone(), value));
                        if let Some(next) = page.next_before {
                            query.before = Some(next);
                            query.snapshot_id = Some(page.snapshot_id);
                            page_index += 1;
                        } else {
                            break;
                        }
                    }
                    Err(error) => {
                        push_error(side, normalization, &mut captures, name, error)?;
                        break;
                    }
                }
            }
            if scope.include_roster {
                let mut roster_query = SessionQuery {
                    harness_id: scope.harness_id.clone(),
                    limit,
                    snapshot_id: Some(expected_snapshot),
                    before: None,
                    session_keys: None,
                };
                let mut page_index = 0usize;
                loop {
                    if page_index >= MAX_SURFACE_PAGES {
                        return Err(Mismatch::new(
                            format!("roster.scope{scope_index}.limit{limit}"),
                            "pagination exceeded safety bound",
                        ));
                    }
                    let name = format!("roster.scope{scope_index}.limit{limit}.page{page_index}");
                    match reader.read_roster_sessions(&roster_query) {
                        Ok(page) => {
                            check_snapshot(
                                side,
                                normalization,
                                page.snapshot_id,
                                expected_label,
                                &name,
                            )?;
                            let view = session_page_view(&page);
                            let value = capture_serialized(side, normalization, &name, &view)?;
                            captures.push((name.clone(), value));
                            if let Some(next) = page.next_before {
                                roster_query.before = Some(next);
                                roster_query.snapshot_id = Some(page.snapshot_id);
                                page_index += 1;
                            } else {
                                break;
                            }
                        }
                        Err(error) => {
                            push_error(side, normalization, &mut captures, name, error)?;
                            break;
                        }
                    }
                }
            }
        }
    }

    if plan.include_roster_preview {
        for &limit in &plan.limits {
            let name = format!("roster_preview.limit{limit}");
            match reader.read_roster_preview(limit) {
                Ok(page) => {
                    check_snapshot(side, normalization, page.snapshot_id, expected_label, &name)?;
                    let view = session_page_view(&page);
                    let value = capture_serialized(side, normalization, &name, &view)?;
                    captures.push((name, value));
                }
                Err(error) => push_error(side, normalization, &mut captures, name, error)?,
            }
        }
    }

    for (scope_index, scope) in plan.worker_sessions.iter().enumerate() {
        for &limit in &plan.limits {
            let mut query = ObservationQuery::latest(limit);
            query.harness_id = Some(scope.harness_id.clone());
            query.session_id = Some(scope.session_id.clone());
            query.snapshot_id = Some(expected_snapshot);
            let mut page_index = 0usize;
            loop {
                if page_index >= MAX_SURFACE_PAGES {
                    return Err(Mismatch::new(
                        format!("worker_sessions.scope{scope_index}.limit{limit}"),
                        "pagination exceeded safety bound",
                    ));
                }
                let name =
                    format!("worker_sessions.scope{scope_index}.limit{limit}.page{page_index}");
                match reader.read_worker_observations(&query, scope.worker_id.as_deref()) {
                    Ok(page) => {
                        check_snapshot(
                            side,
                            normalization,
                            page.snapshot_id,
                            expected_label,
                            &name,
                        )?;
                        let value = capture_serialized(side, normalization, &name, &page)?;
                        captures.push((name.clone(), value));
                        if !page.has_more {
                            break;
                        }
                        let Some(position) = page.older_position() else {
                            return Err(Mismatch::new(
                                format!("{name}.has_more"),
                                "page reported more rows without an older cursor",
                            ));
                        };
                        query.before = Some(position);
                        query.snapshot_id = Some(page.snapshot_id);
                        page_index += 1;
                    }
                    Err(error) => {
                        push_error(side, normalization, &mut captures, name, error)?;
                        break;
                    }
                }
            }
        }
    }

    for (scope_index, scope) in plan.worker_turns.iter().enumerate() {
        for &limit in &plan.limits {
            let mut query = ObservationQuery::latest(limit);
            query.harness_id = Some(scope.harness_id.clone());
            query.session_id = Some(scope.session_id.clone());
            query.snapshot_id = Some(expected_snapshot);
            let mut page_index = 0usize;
            loop {
                if page_index >= MAX_SURFACE_PAGES {
                    return Err(Mismatch::new(
                        format!("worker_turns.scope{scope_index}.limit{limit}"),
                        "pagination exceeded safety bound",
                    ));
                }
                let name = format!("worker_turns.scope{scope_index}.limit{limit}.page{page_index}");
                match reader.read_worker_turn_observations(
                    &query,
                    &scope.turn_id,
                    scope.worker_id.as_deref(),
                ) {
                    Ok(page) => {
                        check_snapshot(
                            side,
                            normalization,
                            page.snapshot_id,
                            expected_label,
                            &name,
                        )?;
                        let value = capture_serialized(side, normalization, &name, &page)?;
                        captures.push((name.clone(), value));
                        if !page.has_more {
                            break;
                        }
                        let Some(position) = page.older_position() else {
                            return Err(Mismatch::new(
                                format!("{name}.has_more"),
                                "page reported more rows without an older cursor",
                            ));
                        };
                        query.before = Some(position);
                        query.snapshot_id = Some(page.snapshot_id);
                        page_index += 1;
                    }
                    Err(error) => {
                        push_error(side, normalization, &mut captures, name, error)?;
                        break;
                    }
                }
            }
        }
    }

    for (scope_index, scope) in plan.turns.iter().enumerate() {
        for &limit in &plan.limits {
            let mut query = ObservationQuery::latest(limit);
            query.harness_id = Some(scope.harness_id.clone());
            query.session_id = Some(scope.session_id.clone());
            query.snapshot_id = Some(expected_snapshot);
            let mut page_index = 0usize;
            loop {
                if page_index >= MAX_SURFACE_PAGES {
                    return Err(Mismatch::new(
                        format!("turns.scope{scope_index}.limit{limit}"),
                        "pagination exceeded safety bound",
                    ));
                }
                let name = format!("turns.scope{scope_index}.limit{limit}.page{page_index}");
                match reader.read_turn_observations(&query, &scope.turn_id) {
                    Ok(page) => {
                        check_snapshot(
                            side,
                            normalization,
                            page.snapshot_id,
                            expected_label,
                            &name,
                        )?;
                        let value = capture_serialized(side, normalization, &name, &page)?;
                        captures.push((name.clone(), value));
                        if !page.has_more {
                            break;
                        }
                        let Some(position) = page.older_position() else {
                            return Err(Mismatch::new(
                                format!("{name}.has_more"),
                                "page reported more rows without an older cursor",
                            ));
                        };
                        query.before = Some(position);
                        query.snapshot_id = Some(page.snapshot_id);
                        page_index += 1;
                    }
                    Err(error) => {
                        push_error(side, normalization, &mut captures, name, error)?;
                        break;
                    }
                }
            }
        }
    }

    for (scope_index, scope) in plan.projections.iter().enumerate() {
        for &limit in &plan.limits {
            let mut query = ObservationQuery::latest(limit);
            query.harness_id = scope.harness_id.clone();
            query.session_id = scope.session_id.clone();
            query.snapshot_id = Some(expected_snapshot);
            let worker_filter = scope.worker_filter.as_ref().map(|worker| worker.as_deref());
            let mut page_index = 0usize;
            loop {
                if page_index >= MAX_SURFACE_PAGES {
                    return Err(Mismatch::new(
                        format!("projections.scope{scope_index}.limit{limit}"),
                        "pagination exceeded safety bound",
                    ));
                }
                let name = format!("projections.scope{scope_index}.limit{limit}.page{page_index}");
                match reader.read_projected_history(
                    &query,
                    &scope.projection,
                    scope.turn_id.as_deref(),
                    worker_filter,
                    scope.allowed_sources.as_ref(),
                ) {
                    Ok(page) => {
                        check_snapshot(
                            side,
                            normalization,
                            page.snapshot_id,
                            expected_label,
                            &name,
                        )?;
                        let value = capture_serialized(side, normalization, &name, &page)?;
                        captures.push((name.clone(), value));
                        if !page.has_more {
                            break;
                        }
                        let Some(position) = page.older_position() else {
                            return Err(Mismatch::new(
                                format!("{name}.has_more"),
                                "page reported more rows without an older cursor",
                            ));
                        };
                        query.before = Some(position);
                        query.snapshot_id = Some(page.snapshot_id);
                        page_index += 1;
                    }
                    Err(error) => {
                        push_error(side, normalization, &mut captures, name, error)?;
                        break;
                    }
                }
            }
        }
    }

    for (scope_index, scope) in plan.usage.iter().enumerate() {
        let name = format!("usage.scope{scope_index}");
        let query = UsageHistoryQuery {
            source_id: scope.source_id.clone(),
            session_id: scope.session_id.clone(),
            snapshot_id: Some(expected_snapshot),
            end_unix_ns: scope.end_unix_ns,
        };
        match reader.read_usage_history(&query, scope.allowed_sources.as_ref()) {
            Ok(page) => {
                check_snapshot(side, normalization, page.snapshot_id, expected_label, &name)?;
                let value = capture_serialized(side, normalization, &name, &page)?;
                captures.push((name, value));
            }
            Err(error) => push_error(side, normalization, &mut captures, name, error)?,
        }
    }

    for (scope_index, scope) in plan.requests.iter().enumerate() {
        for &limit in &plan.limits {
            let mut query = RequestQuery {
                source_id: scope.source_id.clone(),
                session_id: scope.session_id.clone(),
                snapshot_id: Some(expected_snapshot),
                after: None,
                limit,
            };
            let mut page_index = 0usize;
            loop {
                if page_index >= MAX_SURFACE_PAGES {
                    return Err(Mismatch::new(
                        format!("requests.scope{scope_index}.limit{limit}"),
                        "pagination exceeded safety bound",
                    ));
                }
                let name = format!("requests.scope{scope_index}.limit{limit}.page{page_index}");
                match reader.read_pending_requests(&query, scope.allowed_sources.as_ref()) {
                    Ok(Some(page)) => {
                        check_snapshot(
                            side,
                            normalization,
                            page.snapshot_id,
                            expected_label,
                            &name,
                        )?;
                        let view = request_page_view(&page);
                        let next = page.next.clone();
                        let value = capture_serialized(side, normalization, &name, &view)?;
                        captures.push((name.clone(), value));
                        if let Some(next) = next {
                            query.after = Some(next);
                            query.snapshot_id = Some(page.snapshot_id);
                            page_index += 1;
                        } else {
                            break;
                        }
                    }
                    Ok(None) => {
                        captures.push((name, Value::Null));
                        break;
                    }
                    Err(error) => {
                        push_error(side, normalization, &mut captures, name, error)?;
                        break;
                    }
                }
            }
        }
    }

    Ok(captures)
}
