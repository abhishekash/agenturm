//! Read bounded metadata pages and identify recorded failure candidates.

use super::{InvestigationOptions, MAX_PAGE, USAGE, digest, id, required, token};
use agenturm_kernel::retained_history::{FailureKind as Kind, RetainedFindingMode};
use agenturm_kernel::{ExtensionId, ObservationPosition, ReadSnapshot};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const MAX_SESSION_ID_BYTES: usize = 512;

fn scope_id(value: &str) -> bool {
    value.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        && value.len() <= MAX_SESSION_ID_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._:/-".contains(&byte))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct FailureSearch {
    filters: Filters,
    limit: usize,
    cursor: Option<Cursor>,
    snapshot_id: Option<ReadSnapshot>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
struct Filters {
    source_id: Option<ExtensionId>,
    session_id: Option<String>,
    kind: Option<Kind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    worker_id: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    version: u16,
    binding_sha256: String,
    before: ObservationPosition,
    mode: RetainedFindingMode,
}

const CURSOR_VERSION: u16 = 2;

pub(super) fn parse(args: &[String], broker: bool) -> Result<InvestigationOptions, String> {
    let (pairs, remainder) = args.as_chunks::<2>();
    if !remainder.is_empty() {
        return Err(USAGE.into());
    }
    let mut options = BTreeMap::new();
    for [flag, value] in pairs {
        if !flag.starts_with("--")
            || value.is_empty()
            || value.starts_with("--")
            || options.insert(flag.as_str(), value.as_str()).is_some()
        {
            return Err(USAGE.into());
        }
    }
    let db = if broker {
        None
    } else {
        Some(required(&mut options, "--db")?.into())
    };
    let source_id = options
        .remove("--source-id")
        .map(ExtensionId::parse)
        .transpose()
        .map_err(|_| "Invalid investigation source")?;
    let session_id = options.remove("--session-id").map(str::to_owned);
    if session_id
        .as_deref()
        .is_some_and(|session| !scope_id(session))
    {
        return Err("Invalid investigation session".into());
    }
    let kind = match options.remove("--kind") {
        None => None,
        Some("lifecycle") => Some(Kind::Lifecycle),
        Some("tool") => Some(Kind::Tool),
        Some("mcp") => Some(Kind::Mcp),
        Some("check") => Some(Kind::Check),
        Some("trace") => Some(Kind::Trace),
        Some("log") => Some(Kind::Log),
        _ => return Err("Invalid failure candidate kind".into()),
    };
    let limit = options
        .remove("--limit")
        .map(str::parse::<usize>)
        .transpose()
        .map_err(|_| "Investigation limit must be 1..100")?
        .unwrap_or(30);
    if !(1..=MAX_PAGE).contains(&limit) {
        return Err("Investigation limit must be 1..100".into());
    }
    let cursor: Option<Cursor> = options
        .remove("--cursor")
        .map(|raw| {
            token::<Cursor>(raw)
                .ok()
                .filter(|cursor| cursor.version == CURSOR_VERSION)
                .ok_or("Invalid or obsolete failure cursor. Restart the search without --cursor.")
        })
        .transpose()?;
    if cursor.as_ref().is_some_and(|cursor| {
        !digest(&cursor.binding_sha256)
            || !id(&cursor.before.event_id)
            || ExtensionId::parse(&cursor.before.harness_id).is_err()
            || source_id
                .as_ref()
                .is_some_and(|source| source.as_str() != cursor.before.harness_id)
    }) {
        return Err("Invalid failure investigation cursor".into());
    }
    if !options.is_empty() {
        return Err(USAGE.into());
    }
    Ok(InvestigationOptions {
        db,
        config: None,
        action: super::Action::Failures(FailureSearch {
            filters: Filters {
                source_id,
                session_id,
                kind,
                turn_id: None,
                worker_id: None,
            },
            limit,
            cursor,
            snapshot_id: None,
        }),
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl FailureSearch {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(super) fn for_cockpit(request: &agenturm_ui::InvestigationRead) -> Result<Self, String> {
        let owner = request.owner.as_ref();
        let source_id = owner
            .map(|owner| ExtensionId::parse(&owner.source))
            .transpose()
            .map_err(|_| "Invalid investigation source")?;
        if owner.is_some_and(|owner| {
            !scope_id(&owner.session)
                || owner.turn.as_deref().is_some_and(|turn| !scope_id(turn))
                || owner
                    .worker
                    .as_deref()
                    .is_some_and(|worker| !scope_id(worker) || owner.turn.is_none())
        }) {
            return Err("Invalid investigation session, turn, or worker scope".into());
        }
        let cursor: Option<Cursor> = request.cursor.as_deref().map(token).transpose()?;
        if cursor
            .as_ref()
            .is_some_and(|cursor| cursor.version != CURSOR_VERSION)
        {
            return Err("Invalid failure investigation cursor".into());
        }
        Ok(Self {
            filters: Filters {
                source_id,
                session_id: owner.map(|owner| owner.session.clone()),
                kind: None,
                turn_id: owner.and_then(|owner| owner.turn.clone()),
                worker_id: owner.and_then(|owner| owner.worker.clone()),
            },
            limit: super::COCKPIT_PAGE_LIMIT,
            cursor,
            snapshot_id: request.snapshot_id,
        })
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) struct FailureCandidate<'a> {
    pub row: &'a agenturm_kernel::Observation,
    kind: Kind,
    result: &'a str,
    category: Option<&'a str>,
    pub snapshot_id: ReadSnapshot,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl FailureCandidate<'_> {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(super) fn label(&self) -> &'static str {
        match (self.kind, self.result) {
            (Kind::Lifecycle, "interrupted") => "Lifecycle interrupted",
            (Kind::Lifecycle, _) => "Lifecycle failed",
            (Kind::Tool, "denied") => "Tool denied",
            (Kind::Tool, _) => "Tool failed",
            (Kind::Mcp, "denied") => "MCP denied",
            (Kind::Mcp, _) => "MCP failed",
            (Kind::Check, _) => "Check failed",
            (Kind::Trace, _) => "Trace error",
            (Kind::Log, "fatal") => "Fatal log",
            (Kind::Log, _) => "Error log",
        }
    }

    fn reference(&self, history_binding: &str) -> Option<super::SourceReference> {
        if self.kind != Kind::Tool
            || self.category != Some("shell")
            || !self.row.event_id.starts_with("codex:")
            || !self.row.event_id.ends_with(":tool")
        {
            return None;
        }
        let mut reference = super::native::candidate(
            self.row,
            super::EvidenceKind::Command,
            history_binding,
            self.snapshot_id,
        )?;
        reference.version = 2;
        reference.valid().then_some(reference)
    }

    pub(super) fn encoded_reference(
        &self,
        history_binding: &str,
    ) -> Result<Option<String>, String> {
        self.reference(history_binding)
            .as_ref()
            .map(super::native::encoded)
            .transpose()
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) struct Coverage {
    pub snapshot_id: ReadSnapshot,
    pub inspected: usize,
    pub matched: usize,
    pub next_cursor: Option<String>,
    pub mode: RetainedFindingMode,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn scan(
    search: &FailureSearch,
    history: &dyn agenturm_kernel::ObservationStore,
    history_binding: &str,
    mut visit: impl FnMut(FailureCandidate<'_>) -> Result<(), String>,
    mut visit_page: impl FnMut(&[agenturm_kernel::Observation], bool, ReadSnapshot),
) -> Result<Coverage, String> {
    use super::native::{encoded, hash};
    use agenturm_kernel::{ObservationQuery, retained_history::FindingProjection};

    let binding = hash((
        "agenturm-failure-search/2",
        history_binding,
        &search.filters,
    ))?;
    if let Some(cursor) = &search.cursor
        && cursor.binding_sha256 != hash((&binding, cursor.mode, &cursor.before))?
    {
        return Err("Failure cursor belongs to another query, history, or snapshot".into());
    }
    let before = search.cursor.as_ref().map(|cursor| cursor.before.clone());
    let snapshot_id = super::pinned_snapshot(search.snapshot_id, before.as_ref())?;
    let query = ObservationQuery {
        harness_id: search
            .filters
            .source_id
            .as_ref()
            .map(|id| id.as_str().to_owned()),
        session_id: search.filters.session_id.clone(),
        snapshot_id,
        before,
        limit: search.limit,
    };
    let turn = search.filters.turn_id.as_deref();
    let worker = search.filters.worker_id.as_deref();
    let projected = history.query_retained_findings(
        &query,
        FindingProjection::Failures(search.filters.kind),
        turn,
        turn.map(|_| worker),
    )?;
    let mode = if projected.is_some() {
        RetainedFindingMode::Projected
    } else {
        RetainedFindingMode::BoundedScan
    };
    if search
        .cursor
        .as_ref()
        .is_some_and(|cursor| cursor.mode != mode)
    {
        return Err("Failure cursor belongs to another reader; restart the search".into());
    }
    let (page, incident_page) = match (projected, turn) {
        (Some(page), None) => {
            let raw = history.query_observations(&query)?;
            (page, Some(raw))
        }
        (Some(page), Some(_)) => (page, None),
        (None, Some(turn)) => (
            history.query_worker_turn_observations(&query, turn, worker)?,
            None,
        ),
        (None, None) => (history.query_observations(&query)?, None),
    };
    if snapshot_id.is_some_and(|snapshot| snapshot != page.snapshot_id) {
        return Err("Failure reader returned a different snapshot".into());
    }
    if let Some(raw) = &incident_page {
        if raw.snapshot_id != page.snapshot_id {
            return Err("Failure reader returned a different snapshot".into());
        }
        visit_page(&raw.observations, raw.has_more, raw.snapshot_id);
    } else {
        visit_page(&page.observations, page.has_more, page.snapshot_id);
    }
    let mut matched = 0;
    for row in page.observations.iter().rev() {
        let Some((kind, result, category)) = Kind::classify(&row.kind) else {
            continue;
        };
        if search
            .filters
            .kind
            .is_some_and(|requested| requested != kind)
        {
            continue;
        }
        visit(FailureCandidate {
            row,
            kind,
            result,
            category,
            snapshot_id: page.snapshot_id,
        })?;
        matched += 1;
    }
    let next_cursor = if page.has_more {
        // A compatibility scan can match nothing. Advance from the oldest
        // row examined, never from the oldest result (or the lookahead row).
        let before = page
            .older_position()
            .filter(|position| Some(position) != query.before.as_ref())
            .ok_or("Failure investigation pagination did not advance")?;
        Some(encoded(&Cursor {
            version: CURSOR_VERSION,
            binding_sha256: hash((&binding, mode, &before))?,
            before,
            mode,
        })?)
    } else {
        None
    };
    Ok(Coverage {
        snapshot_id: page.snapshot_id,
        inspected: page.observations.len(),
        matched,
        next_cursor,
        mode,
    })
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn emit_page(
    search: &FailureSearch,
    history: &dyn agenturm_kernel::ObservationStore,
    history_binding: &str,
    output: &mut dyn std::io::Write,
) -> Result<(), String> {
    use super::native::{emit, position};
    use agenturm_kernel::ObservationKind;
    use serde_json::json;

    let coverage = scan(
        search,
        history,
        history_binding,
        |item| {
            let row = item.row;
            let mut record = json!({
                "type":"failure_candidate", "kind":item.kind, "reported_result":item.result,
                "category":item.category, "source_id":row.harness_id, "identity":row.identity,
                "position":position(row, item.snapshot_id),
            });
            if let ObservationKind::TraceSpan(span) = &row.kind {
                record["trace_id"] = json!(span.trace_id);
                record["span_id"] = json!(span.span_id);
            }
            if let ObservationKind::OtlpErrorLog(log) = &row.kind {
                record["severity_number"] = json!(log.severity_number);
                if let Some(trace_id) = &log.trace_id {
                    record["trace_id"] = json!(trace_id);
                }
                if let Some(span_id) = &log.span_id {
                    record["span_id"] = json!(span_id);
                }
            }
            if let Some(reference) = item.encoded_reference(history_binding)? {
                record["source_reference"] = json!(reference);
            }
            emit(output, record)
        },
        |_, _, _| {},
    )?;
    emit(
        output,
        json!({
            "type":"coverage", "format":"agenturm-investigation-failures/1",
            "snapshot_id":coverage.snapshot_id, "observations_examined":coverage.inspected,
            "matched":coverage.matched, "next_cursor":coverage.next_cursor,
            "read_mode":coverage.mode,
            "scope_exhausted":coverage.next_cursor.is_none(),
            "retained_reported_evidence_only":true,
        }),
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn reported_tool_failure(row: &agenturm_kernel::Observation) -> bool {
    matches!(Kind::classify(&row.kind), Some((Kind::Tool, _, _)))
}
