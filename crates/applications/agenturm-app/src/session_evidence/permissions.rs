//! Permission history from admitted facts, not effective permission state.

use agenturm_kernel::native_review::{NativeRequestKind, NativeRequestState};
use agenturm_kernel::permission::{
    PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
};
use agenturm_kernel::{Observation, ObservationKind, ObservationScope};
use agenturm_ui::{
    PermissionEvent, PermissionEventKind, PermissionEventRef, RequestEntry, RequestProof,
    WorkAnchor,
};
use std::collections::BTreeMap;

// A repeated identity is ambiguous, even when the displayed metadata agrees.
#[derive(Default)]
struct Unique<T>(Option<T>, bool);

/// Public presentation of an admitted permission decision. Worker-owned
/// capability and target can carry private source text, so only main-session
/// rows disclose them; worker rows keep the closed decision and scope labels.
pub(super) struct PermissionPresentation<'a> {
    decision: &'static str,
    scope: &'static str,
    capability: Option<&'a str>,
    target: Option<&'a str>,
    origin: &'static str,
    request_id: Option<&'a str>,
}

pub(super) fn presentation<'a>(
    row: &Observation,
    decision: &'a PermissionDecision,
) -> PermissionPresentation<'a> {
    let reveal = row.identity.worker_id.is_none();
    PermissionPresentation {
        decision: decision_label(decision.decision),
        scope: super::scope_label(decision.scope),
        capability: reveal.then_some(decision.capability.as_str()),
        target: reveal.then_some(decision.target.as_str()),
        origin: origin_label(decision.origin),
        request_id: decision.request_id.as_deref(),
    }
}

impl PermissionPresentation<'_> {
    pub(super) fn activity_value(&self) -> String {
        match (self.capability, self.target) {
            (Some(capability), Some(target)) => {
                format!("{} {capability} · {target} · {}", self.decision, self.scope)
            }
            _ => format!("{} · {}", self.decision, self.scope),
        }
    }

    pub(super) fn work_log_label(&self) -> String {
        match (self.capability, self.target) {
            (Some(capability), Some(target)) => {
                format!("Permission {} · {capability} · {target}", self.decision)
            }
            _ => format!("Permission {} · {}", self.decision, self.scope),
        }
    }

    pub(super) fn fingerprint(&self) -> String {
        match (self.capability, self.target) {
            (Some(capability), Some(target)) => format!(
                "permission:{}:{}:{}:{}:{capability}:{target}",
                self.decision,
                self.scope,
                self.origin,
                self.request_id.unwrap_or("")
            ),
            _ => format!("permission:{}:{}", self.decision, self.scope),
        }
    }
}

fn decision_label(decision: PermissionDecisionKind) -> &'static str {
    match decision {
        PermissionDecisionKind::Allowed => "allowed",
        PermissionDecisionKind::Denied => "denied",
    }
}

fn origin_label(origin: PermissionOrigin) -> &'static str {
    match origin {
        PermissionOrigin::User => "User",
        PermissionOrigin::Automatic => "Automatic",
        PermissionOrigin::Rule => "Rule",
        PermissionOrigin::Unknown => "Unknown",
    }
}

impl<T: Copy> Unique<T> {
    fn insert(&mut self, value: T) {
        self.1 |= self.0.replace(value).is_some();
    }

    fn get(&self) -> Option<T> {
        if self.1 { None } else { self.0 }
    }
}

#[derive(Default)]
struct Operation {
    request: Unique<usize>,
    decision: Unique<usize>,
    start: Unique<usize>,
    outcome: Unique<usize>,
}

pub(crate) fn project(
    evidence: &[&Observation],
    owner: &WorkAnchor,
    request: Option<&RequestEntry>,
    proof: &RequestProof,
) -> Vec<PermissionEvent> {
    use PermissionEventKind::{Closure, Decision, Outcome, Request};
    if request.is_some_and(|request| &request.owner != owner) {
        return Vec::new();
    }
    let mut latest = BTreeMap::new();
    for &row in evidence {
        if row.harness_id.as_str() != owner.source {
            continue;
        }
        let current = latest.entry(row.event_id.as_str()).or_insert(row);
        if row.revision > current.revision {
            *current = row;
        }
    }
    let mut rows: Vec<_> = latest
        .into_values()
        .filter(|row| {
            row.identity.scope == ObservationScope::Session
                && row.identity.session_id.as_deref() == Some(owner.session.as_str())
                && in_scope(row, owner)
        })
        .collect();
    rows.sort_unstable_by_key(|&row| {
        let phase = match &row.kind {
            ObservationKind::NativeRequest(native)
                if native.state == NativeRequestState::Requested =>
            {
                0
            }
            ObservationKind::PermissionDecision(_) => 1,
            ObservationKind::NativeRequest(_) => 2,
            _ => 3,
        };
        (row.observed_at_unix_ns, phase, row.event_id.as_str())
    });

    let mut requests = BTreeMap::<_, Unique<usize>>::new();
    let mut decisions = BTreeMap::<_, Unique<usize>>::new();
    let mut operations = BTreeMap::<_, Operation>::new();
    for (i, row) in rows.iter().copied().enumerate() {
        // A broader grant is visible as metadata only, never a bridge into another worker.
        if row.identity.worker_id != owner.worker {
            continue;
        }
        let operation = operation_key(row).map(|key| operations.entry(key).or_default());
        match &row.kind {
            ObservationKind::NativeRequest(native)
                if native.state == NativeRequestState::Requested =>
            {
                requests
                    .entry(request_key(row, &native.request_id))
                    .or_default()
                    .insert(i);
                if native.request_kind == NativeRequestKind::Approval
                    && let Some(op) = operation
                {
                    op.request.insert(i);
                }
            }
            ObservationKind::PermissionDecision(decision) => {
                if let Some(id) = &decision.request_id {
                    decisions.entry(request_key(row, id)).or_default().insert(i);
                }
                if let Some(op) = operation {
                    op.decision.insert(i);
                }
            }
            ObservationKind::Tool { result, .. } | ObservationKind::McpCall { result, .. } => {
                if let Some(op) = operation {
                    if result == "started" {
                        op.start.insert(i);
                    } else if outcome_label(result).is_some() {
                        op.outcome.insert(i);
                    }
                }
            }
            _ => {}
        }
    }

    let reference = |row: &Observation| {
        let event_owner = WorkAnchor {
            source: owner.source.clone(),
            session: owner.session.clone(),
            worker: row.identity.worker_id.clone(),
            turn: row.identity.turn_id.clone(),
        };
        let event_proof = request
            .filter(|entry| {
                entry.owner == event_owner
                    && entry.event_id == row.event_id
                    && entry.revision == row.revision
            })
            .map_or(proof, |entry| &entry.proof);
        PermissionEventRef {
            owner: event_owner,
            event_id: row.event_id.clone(),
            revision: row.revision,
            proof: event_proof.clone(),
        }
    };
    let request_for = |row: &Observation, id: &str, kind| {
        let i = requests.get(&request_key(row, id))?.get()?;
        match &rows[i].kind {
            ObservationKind::NativeRequest(native)
                if native.request_kind == kind && compatible_operation(row, rows[i]) =>
            {
                Some(i)
            }
            _ => None,
        }
    };

    let mut events = Vec::new();
    for (i, row) in rows.iter().copied().enumerate() {
        let mut linked_request = None;
        let mut linked_decision = None;
        let mut fields = Vec::new();
        let (kind, label) = match &row.kind {
            ObservationKind::NativeRequest(native) => {
                fields.push(super::metric(
                    "Request",
                    match native.request_kind {
                        NativeRequestKind::Approval => "Approval",
                        NativeRequestKind::UserInput => "User input",
                    },
                ));
                match native.state {
                    NativeRequestState::Requested => (Request, "Request observed"),
                    NativeRequestState::Closed => {
                        linked_request = request_for(row, &native.request_id, native.request_kind);
                        if native.request_kind == NativeRequestKind::Approval {
                            linked_decision = decisions
                                .get(&request_key(row, &native.request_id))
                                .and_then(Unique::get)
                                .filter(|&d| {
                                    compatible_operation(row, rows[d])
                                        && linked_request
                                            .is_none_or(|r| compatible_operation(rows[r], rows[d]))
                                });
                        }
                        (
                            Closure,
                            if linked_decision.is_some() {
                                "Request closed"
                            } else {
                                "Request closed · decision unobserved"
                            },
                        )
                    }
                }
            }
            ObservationKind::PermissionDecision(decision) => {
                if row.identity.worker_id == owner.worker {
                    linked_request = decision
                        .request_id
                        .as_deref()
                        .and_then(|id| request_for(row, id, NativeRequestKind::Approval));
                    fields.push(super::metric("Capability", decision.capability.as_str()));
                    fields.push(super::metric("Target", decision.target.as_str()));
                }
                fields.push(super::metric("Scope", super::scope_label(decision.scope)));
                fields.push(super::metric(
                    "Origin",
                    match decision.origin {
                        PermissionOrigin::User => "User",
                        PermissionOrigin::Automatic => "Automatic",
                        PermissionOrigin::Rule => "Rule",
                        PermissionOrigin::Unknown => "Unknown",
                    },
                ));
                (
                    Decision,
                    match decision.decision {
                        PermissionDecisionKind::Allowed => "Allowed",
                        PermissionDecisionKind::Denied => "Denied",
                    },
                )
            }
            ObservationKind::Tool { result, .. } | ObservationKind::McpCall { result, .. } => {
                let Some(label) = outcome_label(result) else {
                    continue;
                };
                if let Some(op) = operation_key(row).and_then(|key| operations.get(&key))
                    && op.outcome.get() == Some(i)
                    && !op.start.1
                    && !op.request.1
                    && !op.decision.1
                {
                    linked_request = op.request.get().filter(|&r| {
                        let ObservationKind::NativeRequest(native) = &rows[r].kind else {
                            return false;
                        };
                        request_for(row, &native.request_id, NativeRequestKind::Approval) == Some(r)
                    });
                    // An explicit request ID on a decision must agree with the operation's request.
                    linked_decision = op.decision.get().filter(|&d| {
                        let ObservationKind::PermissionDecision(decision) = &rows[d].kind else {
                            return false;
                        };
                        let Some(id) = decision.request_id.as_deref() else {
                            return true;
                        };
                        decisions.get(&request_key(row, id)).and_then(Unique::get) == Some(d)
                            && op.request.get().is_none_or(|r| {
                                request_for(rows[d], id, NativeRequestKind::Approval) == Some(r)
                            })
                    });
                    if let Some(r) = linked_request
                        && let ObservationKind::NativeRequest(native) = &rows[r].kind
                    {
                        // A decision without an operation can follow an exact request link.
                        let by_request = decisions
                            .get(&request_key(row, &native.request_id))
                            .and_then(Unique::get)
                            .filter(|&d| compatible_operation(row, rows[d]));
                        if op.decision.get().is_none() {
                            linked_decision = by_request;
                        } else if let Some(d) = by_request
                            && linked_decision != Some(d)
                        {
                            linked_decision = None;
                        }
                    }
                    if let Some(d) = linked_decision
                        && linked_request.is_none()
                        && let ObservationKind::PermissionDecision(decision) = &rows[d].kind
                    {
                        linked_request = decision
                            .request_id
                            .as_deref()
                            .and_then(|id| request_for(row, id, NativeRequestKind::Approval));
                    }
                }
                (Outcome, label)
            }
            ObservationKind::Lifecycle { state, .. }
                if state == "paused"
                    && request.is_some_and(|request| {
                        request.event_id == row.event_id && request.revision == row.revision
                    }) =>
            {
                fields.push(super::metric(
                    "Coverage",
                    "Legacy request · the source did not record exact consent metadata",
                ));
                (Request, "Request observed")
            }
            _ => continue,
        };
        events.push(PermissionEvent {
            reference: reference(row),
            linked_request: linked_request.map(|r| reference(rows[r])),
            linked_decision: linked_decision.map(|d| reference(rows[d])),
            kind,
            timestamp: row.observed_at_unix_ns,
            label: label.into(),
            fields,
        });
    }
    if let Some(selected) = request {
        let exact = |reference: &PermissionEventRef| {
            reference.owner == selected.owner
                && reference.event_id == selected.event_id
                && reference.revision == selected.revision
        };
        // Keep unlinked facts separate, and never display another proven
        // request's decision as if it belonged to the selected request.
        events.retain_mut(|event| {
            if exact(&event.reference) {
                return true;
            }
            if event.kind == PermissionEventKind::Request {
                return false;
            }
            if let Some(link) = &event.linked_request {
                return exact(link);
            }
            event.fields.push(super::metric(
                "Association",
                "No exact link to the selected request is recorded",
            ));
            true
        });
    }
    events
}

fn in_scope(row: &Observation, owner: &WorkAnchor) -> bool {
    if let Some(turn) = &owner.turn {
        return row.identity.turn_id.as_ref() == Some(turn)
            && row.identity.worker_id == owner.worker;
    }
    row.identity.worker_id == owner.worker
        || matches!(&row.kind, ObservationKind::PermissionDecision(decision)
            if matches!(decision.scope, PermissionScope::Session | PermissionScope::Project))
}

fn request_key<'a>(row: &'a Observation, id: &'a str) -> (Option<&'a str>, &'a str) {
    (row.identity.turn_id.as_deref(), id)
}

fn operation_key(row: &Observation) -> Option<(Option<&str>, &str)> {
    Some((
        row.identity.turn_id.as_deref(),
        row.identity.operation_id.as_deref()?,
    ))
}

fn compatible_operation(a: &Observation, b: &Observation) -> bool {
    match (&a.identity.operation_id, &b.identity.operation_id) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

fn outcome_label(result: &str) -> Option<&'static str> {
    match result {
        "succeeded" => Some("Execution succeeded"),
        "failed" => Some("Execution failed"),
        "denied" => Some("Tool call denied"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::native_review::NativeRequest;
    use agenturm_kernel::permission::PermissionDecision;
    use agenturm_kernel::{ExtensionId, ObservationIdentity};

    fn owner() -> WorkAnchor {
        WorkAnchor {
            source: "harness.fixture".into(),
            session: "session".into(),
            turn: Some("turn".into()),
            worker: None,
        }
    }

    fn proof(watermark: u64) -> RequestProof {
        RequestProof {
            snapshot_id: watermark.into(),
            history_identity: Some("history".into()),
        }
    }

    fn observed(id: &str, timestamp: u64, op: Option<&str>, kind: ObservationKind) -> Observation {
        let owner = owner();
        let mut identity = ObservationIdentity::session(owner.session);
        identity.turn_id = owner.turn;
        identity.operation_id = op.map(str::to_owned);
        Observation {
            harness_id: ExtensionId::parse(&owner.source).unwrap(),
            event_id: id.into(),
            revision: 0,
            observed_at_unix_ns: timestamp,
            identity,
            kind,
        }
    }

    fn native(id: &str, state: NativeRequestState) -> ObservationKind {
        ObservationKind::NativeRequest(NativeRequest {
            request_id: id.repeat(64),
            request_kind: NativeRequestKind::Approval,
            state,
        })
    }

    fn decision(id: Option<&str>, origin: PermissionOrigin) -> ObservationKind {
        ObservationKind::PermissionDecision(PermissionDecision {
            request_id: id.map(|id| id.repeat(64)),
            decision: PermissionDecisionKind::Allowed,
            capability: "shell".into(),
            target: "echo hello".into(),
            scope: PermissionScope::Once,
            origin,
        })
    }

    fn tool(result: &str) -> ObservationKind {
        ObservationKind::Tool {
            category: "shell".into(),
            result: result.into(),
            operation: None,
        }
    }

    #[test]
    fn user_allow_once_without_execution_and_exact_request_proof() {
        let req = observed(
            "request",
            1,
            Some("op"),
            native("a", NativeRequestState::Requested),
        );
        let allow = observed(
            "decision",
            2,
            None,
            decision(Some("a"), PermissionOrigin::User),
        );
        let started = observed("start", 3, Some("op"), tool("started"));
        let mut entry = RequestEntry {
            owner: owner(),
            event_id: req.event_id.clone(),
            revision: req.revision,
            timestamp: req.observed_at_unix_ns,
            reason: String::new(),
            kind: Some(NativeRequestKind::Approval),
            command: Some("do not display".into()),
            seen: false,
            proof: proof(1),
        };
        let page = proof(3);
        let events = project(&[&allow, &started, &req], &owner(), Some(&entry), &page);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].reference.proof, entry.proof);
        assert_eq!(events[1].kind, PermissionEventKind::Decision);
        assert_eq!(events[1].label, "Allowed");
        assert!(
            events[1]
                .fields
                .iter()
                .any(|row| row.label == "Origin" && row.value == "User")
        );
        assert_eq!(
            events[1].linked_request.as_ref(),
            Some(&events[0].reference)
        );
        assert_eq!(events[1].reference.proof, page);
        entry.revision += 1;
        let events = project(&[&req], &owner(), Some(&entry), &page);
        assert!(
            events.is_empty(),
            "another revision cannot replace the selected occurrence"
        );
    }

    #[test]
    fn automatic_or_rule_decision_can_link_to_an_exact_result_without_a_request() {
        for origin in [PermissionOrigin::Automatic, PermissionOrigin::Rule] {
            let allow = observed("decision", 1, Some("op"), decision(None, origin));
            let result = observed("result", 2, Some("op"), tool("succeeded"));
            let page = proof(2);
            let before = project(&[&allow], &owner(), None, &page);
            let after = project(&[&result, &allow], &owner(), None, &page);
            assert_eq!(after.len(), 2);
            assert_eq!(before[0].reference, after[0].reference);
            assert_eq!(after[1].kind, PermissionEventKind::Outcome);
            assert_eq!(after[1].linked_decision.as_ref(), Some(&after[0].reference));
            assert!(after[1].linked_request.is_none());
        }
    }

    #[test]
    fn identical_commands_link_only_the_proven_operation_and_reuse_is_ambiguous() {
        let a = observed(
            "req-a",
            1,
            Some("op-a"),
            native("a", NativeRequestState::Requested),
        );
        let b = observed(
            "req-b",
            1,
            Some("op-b"),
            native("b", NativeRequestState::Requested),
        );
        let aa = observed(
            "allow-a",
            2,
            Some("op-a"),
            decision(Some("a"), PermissionOrigin::User),
        );
        let bb = observed(
            "allow-b",
            2,
            Some("op-b"),
            decision(Some("b"), PermissionOrigin::User),
        );
        let result = observed("result", 3, Some("op-b"), tool("succeeded"));
        let page = proof(3);
        let events = project(&[&result, &bb, &a, &b, &aa], &owner(), None, &page);
        assert_eq!(events.len(), 5);
        assert_eq!(
            events[4].linked_request.as_ref(),
            Some(&events[1].reference)
        );
        assert_eq!(
            events[4].linked_decision.as_ref(),
            Some(&events[3].reference)
        );

        let mut reused = a.clone();
        reused.identity.operation_id = Some("op-b".into());
        let events = project(&[&result, &bb, &reused, &b], &owner(), None, &page);
        assert_eq!(events.len(), 4);
        assert!(events[3].linked_request.is_none());
        assert!(events[3].linked_decision.is_none());
    }

    #[test]
    fn only_the_session_view_retains_broad_grants_from_another_worker() {
        let mut grant = observed(
            "grant",
            1,
            Some("op"),
            decision(None, PermissionOrigin::Rule),
        );
        grant.identity.worker_id = Some("other-worker".into());
        let ObservationKind::PermissionDecision(d) = &mut grant.kind else {
            unreachable!()
        };
        d.scope = PermissionScope::Project;
        d.target = "private target".into();
        let mut private_result = observed("private-result", 2, Some("op"), tool("succeeded"));
        private_result
            .identity
            .worker_id
            .clone_from(&grant.identity.worker_id);
        let evidence = [&grant, &private_result];
        let mut owner = owner();
        assert!(project(&evidence, &owner, None, &proof(2)).is_empty());
        owner.turn = None;
        let events = project(&evidence, &owner, None, &proof(2));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, PermissionEventKind::Decision);
        assert!(events[0].fields.iter().all(|row| row.label != "Target"));
    }

    #[test]
    fn revisions_precede_scope_and_closure_does_not_imply_a_decision() {
        let request = observed(
            "request",
            1,
            Some("op"),
            native("a", NativeRequestState::Requested),
        );
        let closed = observed(
            "closure",
            2,
            Some("op"),
            native("a", NativeRequestState::Closed),
        );
        let mut revised = request.clone();
        revised.revision = 1;
        revised.identity.session_id = Some("different-session".into());
        let events = project(&[&request, &closed, &revised], &owner(), None, &proof(2));
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, PermissionEventKind::Closure);
        assert_eq!(events[0].label, "Request closed · decision unobserved");
        assert!(events[0].linked_request.is_none());
        assert!(events[0].linked_decision.is_none());
    }
}
