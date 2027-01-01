use agenturm_protocol::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
use agenturm_protocol::observation::{
    Check, FileEdit, Lifecycle, ObservationFact, ObservationRecord, SessionIdentity, Tool,
    WorkerLaunch,
};
use agenturm_protocol::permission::{
    PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
};

const FIXED_BASE_NS: u64 = 1_800_000_000_000_000_000;
const WAITING: &str = "c-6e1b";
const RESUMED: &str = "c-77f3";
const COMPLETED: &str = "c-139a";
const CLOSED: &str = "c-368b";
const CLOSURE_STAGE: &str = "observability=closed-without-decision";
const APPROVAL_REQUEST: &str = "63daa832c89d5e71536d940ad156333ed54a3a0ea3450d741370a36a9dead094";
const INPUT_REQUEST: &str = "4dbceb8ee2794b8a4af7f5907731ee9e6df7f8668c0c94775e4feda236691cbc";
const COMMAND_OPERATION: &str = "o-e764";

// (Session, worker, turn). The worker was explicitly launched in its parent's session.
type Owner = (&'static str, Option<&'static str>, &'static str);
const APPROVAL: Owner = ("s-f261", None, "t-532e");
const PARENT: Owner = ("s-29c7", None, "t-9e82");
const WORKER: Owner = ("s-29c7", Some("w-8ed1"), "t-c4bd");
const REVIEW: Owner = ("s-a702", None, "t-30cf");
const WORKING: Owner = ("s-3fd8", None, "t-524c");

fn record(
    event_id: &str,
    seconds: u64,
    (session, worker, turn): Owner,
    operation: Option<&str>,
    fact: ObservationFact,
) -> ObservationRecord {
    ObservationRecord {
        event_id: event_id.into(),
        revision: 0,
        time_ns: (FIXED_BASE_NS + seconds * 1_000_000_000).to_string(),
        identity: Some(SessionIdentity {
            session_id: session.into(),
            worker_id: worker.map(str::to_owned),
            turn_id: Some(turn.into()),
            operation_id: operation.map(str::to_owned),
        }),
        fact,
    }
}

fn request(id: &str, kind: NativeRequestKind) -> ObservationFact {
    ObservationFact::NativeRequest(NativeRequest {
        request_id: id.into(),
        request_kind: kind,
        state: NativeRequestState::Requested,
    })
}

fn lifecycle(event_id: &str, seconds: u64, owner: Owner, state: &str) -> ObservationRecord {
    record(
        event_id,
        seconds,
        owner,
        None,
        ObservationFact::Lifecycle(Lifecycle {
            state: state.into(),
            reason_code: None,
        }),
    )
}

fn tool_succeeded(category: &str) -> ObservationFact {
    ObservationFact::Tool(Tool {
        category: category.into(),
        result: "succeeded".into(),
        operation: None,
    })
}

fn waiting_records() -> Vec<ObservationRecord> {
    vec![
        record(
            "e-f7e8",
            0,
            APPROVAL,
            Some(COMMAND_OPERATION),
            request(APPROVAL_REQUEST, NativeRequestKind::Approval),
        ),
        record(
            "e-293e",
            179,
            PARENT,
            Some("o-1d93"),
            ObservationFact::WorkerLaunch(WorkerLaunch {
                child_worker_id: "w-8ed1".into(),
            }),
        ),
        record(
            "e-c073",
            180,
            WORKER,
            Some("o-ad31"),
            request(INPUT_REQUEST, NativeRequestKind::UserInput),
        ),
        record(
            "e-b5a8",
            181,
            REVIEW,
            Some("o-3f9c"),
            ObservationFact::Check(Check {
                category: "test".into(),
                result: "passed".into(),
            }),
        ),
        record(
            "e-28fc",
            182,
            REVIEW,
            Some("o-fd4d"),
            ObservationFact::FileEdit(FileEdit {
                updated: 1,
                ..FileEdit::default()
            }),
        ),
        lifecycle("e-89a3", 183, REVIEW, "completed"),
        lifecycle("e-e421", 184, WORKING, "running"),
        // Public tool metadata does not carry the private read path.
        record(
            "e-609f",
            185,
            WORKING,
            Some("o-daf4"),
            tool_succeeded("file"),
        ),
    ]
}

// Rewrite the configured input between polls to advance the story. The cursor keeps
// earlier events immutable, including whether a permission decision was observed.
pub fn poll(
    input: &str,
    cursor: Option<&str>,
) -> Result<(&'static str, Vec<ObservationRecord>), &'static str> {
    // A calendar-sensitive cockpit story supplies its clock in the fixture,
    // not the adapter environment. Replays of the same bytes are identical.
    if let Some((scenario, at)) = input.split_once('@') {
        let base = at.parse::<u64>().map_err(|_| "invalid scenario time")?;
        let (next, mut records) = fixed_scenario(scenario, cursor)?;
        for row in &mut records {
            let offset = row
                .time_ns
                .parse::<u64>()
                .map_err(|_| "invalid fixture time")?
                - FIXED_BASE_NS;
            row.time_ns = base
                .checked_add(offset)
                .ok_or("scenario time overflow")?
                .to_string();
        }
        return Ok((next, records));
    }
    fixed_scenario(input, cursor)
}

fn fixed_scenario(
    input: &str,
    cursor: Option<&str>,
) -> Result<(&'static str, Vec<ObservationRecord>), &'static str> {
    if input == CLOSURE_STAGE && cursor == Some(WAITING) {
        return Ok((
            CLOSED,
            vec![record(
                "e-a48d",
                240,
                APPROVAL,
                Some(COMMAND_OPERATION),
                ObservationFact::NativeRequest(NativeRequest {
                    request_id: APPROVAL_REQUEST.into(),
                    request_kind: NativeRequestKind::Approval,
                    state: NativeRequestState::Closed,
                }),
            )],
        ));
    }
    let (may_resume, may_complete, include_decision) = match input {
        "observability=waiting" | CLOSURE_STAGE => (false, false, false),
        "observability=resumed" => (true, false, true),
        "observability=resumed-without-decision" => (true, false, false),
        "observability=completed" => (true, true, true),
        "observability=completed-without-decision" => (true, true, false),
        _ => return Err("unknown observability scenario stage"),
    };
    match cursor {
        Some("") => Ok((WAITING, waiting_records())),
        Some(WAITING) if may_resume => {
            let mut records = Vec::new();
            if include_decision {
                records.push(record(
                    "e-c458",
                    240,
                    APPROVAL,
                    Some(COMMAND_OPERATION),
                    ObservationFact::PermissionDecision(PermissionDecision {
                        request_id: Some(APPROVAL_REQUEST.into()),
                        decision: PermissionDecisionKind::Allowed,
                        capability: "shell".into(),
                        target: "cargo test -p billing".into(),
                        scope: PermissionScope::Once,
                        origin: PermissionOrigin::User,
                    }),
                ));
            }
            records.push(lifecycle("e-7c30", 241, APPROVAL, "running"));
            Ok((RESUMED, records))
        }
        Some(RESUMED) if may_complete => Ok((
            COMPLETED,
            vec![
                record(
                    "e-d42b",
                    242,
                    APPROVAL,
                    Some(COMMAND_OPERATION),
                    tool_succeeded("shell"),
                ),
                lifecycle("e-09d8", 243, APPROVAL, "completed"),
            ],
        )),
        Some(WAITING) => Ok((WAITING, Vec::new())),
        Some(RESUMED) => Ok((RESUMED, Vec::new())),
        Some(COMPLETED) => Ok((COMPLETED, Vec::new())),
        Some(CLOSED) => Ok((CLOSED, Vec::new())),
        _ => Err("unexpected observability poll cursor"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matched_closure_emits_only_an_answerless_native_request() {
        let (cursor, records) = poll(CLOSURE_STAGE, Some(WAITING)).unwrap();
        assert_eq!(cursor, CLOSED);
        let [closure] = records.as_slice() else {
            panic!("expected exactly one closure fact");
        };
        let wire = serde_json::to_value(closure).unwrap();
        assert_eq!(wire["kind"], "native_request");
        assert_eq!(
            wire["payload"],
            serde_json::json!({
                "request_id": APPROVAL_REQUEST,
                "request_kind": "approval",
                "state": "closed",
            })
        );
        assert!(poll(CLOSURE_STAGE, Some(cursor)).unwrap().1.is_empty());
    }
}
