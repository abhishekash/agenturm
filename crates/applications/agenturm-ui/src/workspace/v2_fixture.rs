//! Deterministic, synthetic developer-workflow fixtures for the V2 interface.
//!
//! Every identifier, timestamp, project path, prompt and observation in this
//! module is synthetic. Nothing here reads the operator's home directory,
//! history database, configured sources or terminal state. Fixture builders
//! take an explicit `now_unix_ns` so callers get reproducible output for the
//! same clock sample while freshness-sensitive scenarios stay relative.
//!
//! The module is test-only wiring in `workspace.rs`:
//! `#[cfg(test)] mod v2_fixture;`.

use super::*;
use agenturm_kernel::native_review::{NativeRequest, NativeRequestKind, NativeRequestState};
use agenturm_kernel::{FileChange, Observation, ObservationIdentity, ObservationKind};

/// Private prompt text that must stay out of every default roster and Home
/// rendering. These sentinels only appear in `PromptSeed::text`.
pub(crate) const PRIVATE_PROMPT_SENTINELS: [&str; 2] =
    ["V2_G01_PRIVATE_PROMPT_9f3c", "V2_G01_PRIVATE_COMMAND_4a17"];

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum ScenarioId {
    Active,
    ExplicitPermission,
    FailedCheck,
    VerifiedCompletion,
    IncompleteHistory,
    WorkerFailure,
    StaleMonitor,
    RepeatedNames,
    PrivateSentinels,
}

impl ScenarioId {
    pub(crate) const ALL: [Self; 9] = [
        Self::Active,
        Self::ExplicitPermission,
        Self::FailedCheck,
        Self::VerifiedCompletion,
        Self::IncompleteHistory,
        Self::WorkerFailure,
        Self::StaleMonitor,
        Self::RepeatedNames,
        Self::PrivateSentinels,
    ];

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Active => "three working agents",
            Self::ExplicitPermission => "explicit permission",
            Self::FailedCheck => "failed check",
            Self::VerifiedCompletion => "verified completion",
            Self::IncompleteHistory => "incomplete history",
            Self::WorkerFailure => "worker failure",
            Self::StaleMonitor => "stale monitor",
            Self::RepeatedNames => "repeated names across sources",
            Self::PrivateSentinels => "private prompt sentinels",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PromptSeed {
    pub(crate) anchor: WorkAnchor,
    pub(crate) event_id: String,
    pub(crate) revision: u32,
    pub(crate) timestamp: u64,
    pub(crate) text: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct EvidenceExpectation {
    pub(crate) event_id: Option<&'static str>,
    pub(crate) summary: &'static str,
}

pub(crate) const fn evidence(
    event_id: Option<&'static str>,
    summary: &'static str,
) -> EvidenceExpectation {
    EvidenceExpectation { event_id, summary }
}

/// Exact developer-facing contract for one synthetic session.
///
/// `visible_state` and every `evidence[].summary` are strings present in the
/// current default view (selected roster/detail or Home) and are asserted
/// positively by tests. `evidence[].event_id` must belong to this exact
/// source/session/worker/turn identity; `None` marks evidence that is absent
/// from coverage. `next_action` is the intended V2 action contract and is
/// future-facing where the current chrome does not yet render an action
/// string (explicit permission already renders its action in Home).
/// `forbidden_claims` must never appear in the default view.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ExpectedAgent {
    pub(crate) identity: WorkAnchor,
    pub(crate) visible_state: &'static str,
    pub(crate) evidence: Vec<EvidenceExpectation>,
    pub(crate) next_action: &'static str,
    pub(crate) forbidden_claims: &'static [&'static str],
}

#[derive(Clone)]
pub(crate) struct PtySeed {
    pub(crate) scenario: ScenarioId,
    pub(crate) catalog: SessionCatalog,
    pub(crate) observations: Vec<Observation>,
    pub(crate) prompts: Vec<PromptSeed>,
}

#[derive(Clone)]
pub(crate) struct WorkflowFixture {
    pub(crate) scenario: ScenarioId,
    pub(crate) title: &'static str,
    pub(crate) now_unix_ns: u64,
    pub(crate) catalog: SessionCatalog,
    pub(crate) observations: Vec<Observation>,
    pub(crate) prompts: Vec<PromptSeed>,
    pub(crate) expected: Vec<ExpectedAgent>,
}

impl WorkflowFixture {
    pub(crate) fn expected_for(&self, row: &RecordedSession) -> Option<&ExpectedAgent> {
        let identity = anchor_for(row);
        self.expected
            .iter()
            .find(|expected| expected.identity == identity)
    }

    pub(crate) fn pty_seed(&self) -> PtySeed {
        PtySeed {
            scenario: self.scenario,
            catalog: self.catalog.clone(),
            observations: self.observations.clone(),
            prompts: self.prompts.clone(),
        }
    }
}

pub(crate) fn anchor_for(row: &RecordedSession) -> WorkAnchor {
    WorkAnchor {
        source: row.harness_id.clone(),
        session: row.session_id.clone(),
        worker: row.worker_id.clone(),
        turn: row.turn_id.clone(),
    }
}

/// Typed fixture registration. New scenarios register here once, with a
/// stable `ScenarioId`, human title and builder.
#[derive(Clone, Copy)]
pub(crate) struct ScenarioSpec {
    pub(crate) id: ScenarioId,
    pub(crate) title: &'static str,
    build: fn(u64) -> WorkflowFixture,
}

impl ScenarioSpec {
    pub(crate) fn build(self, now_unix_ns: u64) -> WorkflowFixture {
        (self.build)(now_unix_ns)
    }
}

pub(crate) const REGISTRY: &[ScenarioSpec] = &[
    ScenarioSpec {
        id: ScenarioId::Active,
        title: "Three fresh working agents across sources",
        build: build_active,
    },
    ScenarioSpec {
        id: ScenarioId::ExplicitPermission,
        title: "Explicit permission request",
        build: build_explicit_permission,
    },
    ScenarioSpec {
        id: ScenarioId::FailedCheck,
        title: "Recorded failed check",
        build: build_failed_check,
    },
    ScenarioSpec {
        id: ScenarioId::VerifiedCompletion,
        title: "Verified completion after final check",
        build: build_verified_completion,
    },
    ScenarioSpec {
        id: ScenarioId::IncompleteHistory,
        title: "Incomplete history coverage",
        build: build_incomplete_history,
    },
    ScenarioSpec {
        id: ScenarioId::WorkerFailure,
        title: "Delegated worker failure attribution",
        build: build_worker_failure,
    },
    ScenarioSpec {
        id: ScenarioId::StaleMonitor,
        title: "Delayed monitor heartbeat",
        build: build_stale_monitor,
    },
    ScenarioSpec {
        id: ScenarioId::RepeatedNames,
        title: "Repeated names across sources",
        build: build_repeated_names,
    },
    ScenarioSpec {
        id: ScenarioId::PrivateSentinels,
        title: "Private prompt boundary",
        build: build_private_sentinels,
    },
];

pub(crate) fn registry() -> &'static [ScenarioSpec] {
    REGISTRY
}

pub(crate) fn registered_scenario(id: ScenarioId, now_unix_ns: u64) -> WorkflowFixture {
    REGISTRY
        .iter()
        .find(|spec| spec.id == id)
        .unwrap_or_else(|| panic!("unregistered V2 fixture scenario {}", id.label()))
        .build(now_unix_ns)
}

pub(crate) fn registered(now_unix_ns: u64) -> Vec<WorkflowFixture> {
    REGISTRY
        .iter()
        .map(|spec| spec.build(now_unix_ns))
        .collect()
}

const SECOND_NS: u64 = 1_000_000_000;
const MINUTE_NS: u64 = 60 * SECOND_NS;
const HOUR_NS: u64 = 60 * MINUTE_NS;
const DAY_NS: u64 = 86_400 * SECOND_NS;
const MAX_FIXTURE_SESSIONS: usize = 8;
const MAX_FIXTURE_OBSERVATIONS: usize = 64;
const MAX_FIXTURE_PROMPTS: usize = 64;
const MAX_ID_BYTES: usize = 160;
const MAX_TITLE_BYTES: usize = 512;
const MAX_PATH_BYTES: usize = 256;
const MAX_SUMMARY_BYTES: usize = 160;
const MAX_PROMPT_BYTES: usize = 1024;
const SHARED_TITLE: &str = "Release verification · 修复";
const LONG_UNICODE_TITLE: &str = "每周发布验证 — Verify checkout retry after transient network failure in payments-service and document the rollback procedure · Cafe\u{301} 👩‍💻 · 修复确认 0123456789abcdefghijklmnopqrstuvwxyz";
const FILE_CHANGE_DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const NATIVE_REQUEST_ID: &str = "1111111111111111111111111111111111111111111111111111111111111111";

struct Builder {
    rows: Vec<RecordedSession>,
    observations: Vec<Observation>,
    prompts: Vec<PromptSeed>,
    expected: Vec<ExpectedAgent>,
    notice: Option<String>,
}

impl Builder {
    fn new(_now: u64) -> Self {
        Self {
            rows: Vec::new(),
            observations: Vec::new(),
            prompts: Vec::new(),
            expected: Vec::new(),
            notice: None,
        }
    }

    fn push(&mut self, row: RecordedSession) {
        self.rows.push(row);
    }

    fn prompts(&mut self, row: &RecordedSession, texts: [&str; 2]) {
        for (index, text) in texts.into_iter().enumerate() {
            let offset = (90 - index as u64 * 30) * SECOND_NS;
            self.prompts.push(PromptSeed {
                anchor: anchor_for(row),
                event_id: format!(
                    "v2-g01-prompt:{}:{}:{}",
                    row.harness_id,
                    row.session_id,
                    index + 1
                ),
                revision: 0,
                timestamp: row.updated_at_unix_ns.saturating_sub(offset),
                text: text.into(),
            });
        }
    }

    fn observe(
        &mut self,
        row: &RecordedSession,
        event_id: &str,
        at: u64,
        operation: Option<&str>,
        kind: ObservationKind,
    ) {
        let mut identity = ObservationIdentity::session(row.session_id.clone());
        identity.turn_id.clone_from(&row.turn_id);
        identity.worker_id.clone_from(&row.worker_id);
        identity.operation_id = operation.map(str::to_owned);
        self.observations.push(Observation {
            harness_id: ExtensionId::parse(row.harness_id.as_str()).expect("synthetic source"),
            identity,
            event_id: event_id.into(),
            revision: 0,
            observed_at_unix_ns: at,
            kind,
        });
    }

    fn expect(
        &mut self,
        row: &RecordedSession,
        visible_state: &'static str,
        evidence: &[EvidenceExpectation],
        next_action: &'static str,
        forbidden_claims: &'static [&'static str],
    ) {
        self.expected.push(ExpectedAgent {
            identity: anchor_for(row),
            visible_state,
            evidence: evidence.to_vec(),
            next_action,
            forbidden_claims,
        });
    }

    fn finish(self, scenario: ScenarioId, title: &'static str, now: u64) -> WorkflowFixture {
        WorkflowFixture {
            scenario,
            title,
            now_unix_ns: now,
            catalog: SessionCatalog {
                sessions: self.rows,
                older: None,
                request_continuation: None,
                local_history_file: None,
                notice: self.notice,
                local_day: synthetic_day_bounds(now),
            },
            observations: self.observations,
            prompts: self.prompts,
            expected: self.expected,
        }
    }
}

/// Synthetic host-local day bounds derived only from the explicit clock
/// sample. The fixture uses UTC-aligned 24-hour windows so the same clock
/// yields the same page interval on every host; the interval is still a
/// valid host-local-day shape rather than an unbounded range.
pub(crate) fn synthetic_day_bounds(now_unix_ns: u64) -> std::ops::Range<u64> {
    let start = now_unix_ns / DAY_NS * DAY_NS;
    start..start.saturating_add(DAY_NS)
}

fn before(now: u64, age: u64) -> u64 {
    now.saturating_sub(age)
}

fn synthetic_row(
    source: &str,
    session_id: &str,
    state: &str,
    title: &str,
    project: &str,
    updated_at: u64,
    turn: &str,
) -> RecordedSession {
    RecordedSession {
        harness_id: source.into(),
        provider_display_name: None,
        session_id: session_id.into(),
        worker_id: None,
        task_title: Some(title.into()),
        native_context: None,
        project_path: Some(project.into()),
        project_origin: Some(ProjectOrigin::NativeRecordedWorkspace),
        updated_at_unix_ns: updated_at,
        snapshot_id: 420.into(),
        state: Some(state.into()),
        reason: None,
        turn_id: Some(turn.into()),
        worker_failures: Vec::new(),
        worker_failures_truncated: false,
        parent_session_id: None,
        relationship_kind: None,
        review_version: ReviewVersion {
            receipt_sequence: 1,
            retained_observations: 1,
        },
        reviewed: false,
        review_status_known: true,
        pending_status_known: true,
        history_identity: Some("v2-g01-synthetic-history".into()),
        pending_requests: Vec::new(),
        home_evidence: HomeEvidence::default(),
    }
}

fn context(
    row: &mut RecordedSession,
    agent_name: Option<&str>,
    agent_role: Option<&str>,
    last_activity: Option<&str>,
    recent_permission: Option<&str>,
) {
    if agent_name.is_none()
        && agent_role.is_none()
        && last_activity.is_none()
        && recent_permission.is_none()
    {
        return;
    }
    row.native_context = Some(Box::new(NativeSessionContext {
        recent_permission: recent_permission.map(Box::<str>::from),
        agent_name: agent_name.map(Box::<str>::from),
        agent_role: agent_role.map(Box::<str>::from),
        agent_path: None,
        model_provider: None,
        last_activity: last_activity.map(Box::<str>::from),
    }));
}

fn add_request(
    row: &mut RecordedSession,
    reason: &str,
    kind: NativeRequestKind,
    command: Option<&str>,
    event_id: &str,
    at: u64,
) {
    let owner = anchor_for(row);
    let proof = RequestProof {
        snapshot_id: row.snapshot_id,
        history_identity: row.history_identity.clone(),
    };
    row.pending_requests.push(RequestEntry {
        owner,
        event_id: event_id.into(),
        revision: 0,
        timestamp: at,
        reason: reason.into(),
        kind: Some(kind),
        command: command.map(Box::<str>::from),
        seen: false,
        proof,
    });
}

fn build_active(now: u64) -> WorkflowFixture {
    let mut builder = Builder::new(now);

    let codex_at = before(now, 15 * SECOND_NS);
    let mut codex = synthetic_row(
        "harness.codex",
        "v2-g01-active-codex",
        "running",
        SHARED_TITLE,
        "/synthetic/v2-g01/checkout",
        codex_at,
        "v2-g01-turn-active-codex",
    );
    context(
        &mut codex,
        Some("Atlas"),
        Some("Release engineer"),
        Some("Running focused regression suite"),
        None,
    );
    codex.home_evidence.working_at_unix_ns = Some(codex_at);
    builder.prompts(
        &codex,
        [
            "Synthetic prompt: inspect checkout retry · 修复",
            "Synthetic prompt: run locked regression suite",
        ],
    );
    builder.observe(
        &codex,
        "v2-g01-active-codex-lifecycle",
        codex_at,
        None,
        ObservationKind::Lifecycle {
            state: "running".into(),
            reason_code: None,
        },
    );
    builder.observe(
        &codex,
        "v2-g01-active-codex-activity",
        before(codex_at, 5 * SECOND_NS),
        None,
        ObservationKind::Activity {
            category: "testing".into(),
        },
    );
    builder.expect(
        &codex,
        "Working",
        &[evidence(
            Some("v2-g01-active-codex-activity"),
            "Running focused regression suite",
        )],
        "Wait for the current check run to finish",
        &[
            "Approval requested",
            "Check failed",
            "Worker failed",
            "Verified complete",
            "Last reported: Running",
        ],
    );
    builder.push(codex);

    let pi_at = before(now, 25 * SECOND_NS);
    let mut pi = synthetic_row(
        "harness.pi",
        "v2-g01-active-pi",
        "running",
        SHARED_TITLE,
        "/synthetic/v2-g01/payments",
        pi_at,
        "v2-g01-turn-active-pi",
    );
    context(
        &mut pi,
        Some("Atlas"),
        Some("Verification engineer"),
        Some("Reading payment adapter"),
        None,
    );
    pi.home_evidence.working_at_unix_ns = Some(pi_at);
    builder.prompts(
        &pi,
        [
            "Synthetic prompt: compare payment adapter states",
            "Synthetic prompt: verify migration rollback",
        ],
    );
    builder.observe(
        &pi,
        "v2-g01-active-pi-lifecycle",
        pi_at,
        None,
        ObservationKind::Lifecycle {
            state: "running".into(),
            reason_code: None,
        },
    );
    builder.observe(
        &pi,
        "v2-g01-active-pi-activity",
        before(pi_at, 5 * SECOND_NS),
        None,
        ObservationKind::Activity {
            category: "reading".into(),
        },
    );
    builder.expect(
        &pi,
        "Working",
        &[evidence(
            Some("v2-g01-active-pi-activity"),
            "Reading payment adapter",
        )],
        "Wait for the current check run to finish",
        &[
            "Approval requested",
            "Check failed",
            "Worker failed",
            "Verified complete",
            "Last reported: Running",
        ],
    );
    builder.push(pi);

    let claude_at = before(now, 35 * SECOND_NS);
    let mut claude = synthetic_row(
        "harness.claude",
        "v2-g01-active-claude",
        "running",
        LONG_UNICODE_TITLE,
        "/synthetic/v2-g01/文档/长期任务",
        claude_at,
        "v2-g01-turn-active-claude",
    );
    context(
        &mut claude,
        Some("Cafe\u{301} 👩‍💻"),
        Some("Réviseur · 修复"),
        Some("Updating 修复 notes"),
        None,
    );
    claude.home_evidence.working_at_unix_ns = Some(claude_at);
    builder.prompts(
        &claude,
        [
            "Synthetic prompt: résumé des changements · 变更摘要",
            "Synthetic prompt: validate Unicode title rendering",
        ],
    );
    builder.observe(
        &claude,
        "v2-g01-active-claude-lifecycle",
        claude_at,
        None,
        ObservationKind::Lifecycle {
            state: "running".into(),
            reason_code: None,
        },
    );
    builder.observe(
        &claude,
        "v2-g01-active-claude-activity",
        before(claude_at, 5 * SECOND_NS),
        None,
        ObservationKind::Activity {
            category: "editing".into(),
        },
    );
    builder.expect(
        &claude,
        "Working",
        &[evidence(
            Some("v2-g01-active-claude-activity"),
            "Updating 修复 notes",
        )],
        "Wait for the current check run to finish",
        &[
            "Approval requested",
            "Check failed",
            "Worker failed",
            "Verified complete",
            "Last reported: Running",
        ],
    );
    builder.push(claude);

    let title = REGISTRY
        .iter()
        .find(|spec| spec.id == ScenarioId::Active)
        .unwrap()
        .title;
    builder.finish(ScenarioId::Active, title, now)
}

fn build_explicit_permission(now: u64) -> WorkflowFixture {
    let mut builder = Builder::new(now);
    let at = before(now, 45 * SECOND_NS);
    let mut row = synthetic_row(
        "harness.codex",
        "v2-g01-permission",
        "paused",
        "Release checkout approval · 支払い承認",
        "/synthetic/v2-g01/payments",
        at,
        "v2-g01-turn-permission",
    );
    context(
        &mut row,
        Some("Gatekeeper"),
        Some("Release engineer"),
        Some("Waiting for permission to run the locked checkout test"),
        Some("Approval requested: cargo test -p checkout --locked"),
    );
    add_request(
        &mut row,
        "codex_approval_request",
        NativeRequestKind::Approval,
        Some("cargo test -p checkout --locked"),
        "v2-g01-permission-request",
        at,
    );
    builder.prompts(
        &row,
        [
            "Synthetic prompt: prepare checkout approval",
            "Synthetic prompt: confirm locked test command",
        ],
    );
    builder.observe(
        &row,
        "v2-g01-permission-lifecycle",
        at,
        None,
        ObservationKind::Lifecycle {
            state: "paused".into(),
            reason_code: Some("codex_approval_request".into()),
        },
    );
    builder.observe(
        &row,
        "v2-g01-permission-request",
        at,
        None,
        ObservationKind::NativeRequest(NativeRequest {
            request_id: NATIVE_REQUEST_ID.into(),
            request_kind: NativeRequestKind::Approval,
            state: NativeRequestState::Requested,
        }),
    );
    builder.expect(
        &row,
        "Approval",
        &[evidence(
            Some("v2-g01-permission-request"),
            "cargo test -p checkout --locked",
        )],
        "Approve cargo test -p checkout --locked",
        &[
            "Check failed",
            "Run failed",
            "Approval granted",
            "Verified complete",
            "Worker failed",
        ],
    );
    builder.push(row);
    let title = REGISTRY
        .iter()
        .find(|spec| spec.id == ScenarioId::ExplicitPermission)
        .unwrap()
        .title;
    builder.finish(ScenarioId::ExplicitPermission, title, now)
}

fn build_failed_check(now: u64) -> WorkflowFixture {
    let mut builder = Builder::new(now);
    let at = before(now, 50 * SECOND_NS);
    let mut row = synthetic_row(
        "harness.pi",
        "v2-g01-failed-check",
        "running",
        "Fix checkout regression · 回帰テスト失敗",
        "/synthetic/v2-g01/checkout",
        at,
        "v2-g01-turn-failed-check",
    );
    context(
        &mut row,
        Some("Verifier"),
        Some("Test engineer"),
        Some("Check failed: cargo test -p checkout --locked"),
        None,
    );
    row.home_evidence.working_at_unix_ns = Some(at);
    builder.prompts(
        &row,
        [
            "Synthetic prompt: reproduce checkout regression",
            "Synthetic prompt: inspect failing locked test",
        ],
    );
    builder.observe(
        &row,
        "v2-g01-failed-check-edit",
        before(at, 30 * SECOND_NS),
        Some("v2-g01-op-failed-edit"),
        ObservationKind::FileChange(FileChange {
            files: 1,
            digest: FILE_CHANGE_DIGEST.into(),
        }),
    );
    builder.observe(
        &row,
        "v2-g01-failed-check-result",
        before(at, 5 * SECOND_NS),
        Some("v2-g01-op-failed-check"),
        ObservationKind::Check {
            category: "test".into(),
            result: "failed".into(),
        },
    );
    builder.observe(
        &row,
        "v2-g01-failed-check-lifecycle",
        at,
        None,
        ObservationKind::Lifecycle {
            state: "running".into(),
            reason_code: None,
        },
    );
    builder.expect(
        &row,
        "Check failed",
        &[evidence(
            Some("v2-g01-failed-check-result"),
            "Check failed: cargo test -p checkout --locked",
        )],
        "Inspect the failed check and fix the regression",
        &[
            "Approval requested",
            "Run failed",
            "Worker failed",
            "Verified complete",
            "Evidence incomplete",
        ],
    );
    builder.push(row);
    let title = REGISTRY
        .iter()
        .find(|spec| spec.id == ScenarioId::FailedCheck)
        .unwrap()
        .title;
    builder.finish(ScenarioId::FailedCheck, title, now)
}

fn build_verified_completion(now: u64) -> WorkflowFixture {
    let mut builder = Builder::new(now);
    let day_start = synthetic_day_bounds(now).start;
    let at = before(now, 120 * SECOND_NS).max(day_start);
    let mut row = synthetic_row(
        "harness.codex",
        "v2-g01-verified",
        "completed",
        "Verified checkout migration · 验证完成",
        "/synthetic/v2-g01/checkout",
        at,
        "v2-g01-turn-verified",
    );
    context(
        &mut row,
        Some("Verifier"),
        Some("Release engineer"),
        Some("Test check passed after final file change"),
        None,
    );
    row.pending_status_known = true;
    row.review_status_known = true;
    row.reviewed = false;
    row.home_evidence.review = Some(Box::new(HomeReview {
        turn: RecordedTurn {
            harness_id: row.harness_id.clone(),
            session_id: row.session_id.clone(),
            turn_id: row.turn_id.clone().expect("synthetic turn"),
            worker_id: None,
            snapshot_id: row.snapshot_id,
            observed_at_unix_ns: at,
            lifecycle: Some(("completed".into(), None)),
        },
        changed_at_unix_ns: at,
        summary: Some("Verified by final test check".into()),
    }));
    builder.prompts(
        &row,
        [
            "Synthetic prompt: finalize checkout migration",
            "Synthetic prompt: confirm passing locked tests",
        ],
    );
    builder.observe(
        &row,
        "v2-g01-verified-edit",
        before(at, 40 * SECOND_NS),
        Some("v2-g01-op-verified-edit"),
        ObservationKind::FileChange(FileChange {
            files: 1,
            digest: FILE_CHANGE_DIGEST.into(),
        }),
    );
    builder.observe(
        &row,
        "v2-g01-verified-check",
        before(at, 20 * SECOND_NS),
        Some("v2-g01-op-verified-check"),
        ObservationKind::Check {
            category: "test".into(),
            result: "passed".into(),
        },
    );
    builder.observe(
        &row,
        "v2-g01-verified-lifecycle",
        at,
        None,
        ObservationKind::Lifecycle {
            state: "completed".into(),
            reason_code: None,
        },
    );
    builder.expect(
        &row,
        "Completed",
        &[
            evidence(
                Some("v2-g01-verified-check"),
                "Test check passed after final file change",
            ),
            evidence(
                Some("v2-g01-verified-lifecycle"),
                "Verified by final test check",
            ),
        ],
        "Review and accept the verified result",
        &[
            "Check failed",
            "Approval requested",
            "Evidence incomplete",
            "Last reported: Completed",
            "Needs rerun",
        ],
    );
    builder.push(row);
    let title = REGISTRY
        .iter()
        .find(|spec| spec.id == ScenarioId::VerifiedCompletion)
        .unwrap()
        .title;
    builder.finish(ScenarioId::VerifiedCompletion, title, now)
}

fn build_incomplete_history(now: u64) -> WorkflowFixture {
    let mut builder = Builder::new(now);
    let at = before(now, 90 * SECOND_NS);
    let mut row = synthetic_row(
        "harness.claude",
        "v2-g01-incomplete",
        "completed",
        "Incomplete history check · 履歴不足",
        "/synthetic/v2-g01/archive",
        at,
        "v2-g01-turn-incomplete",
    );
    context(
        &mut row,
        Some("Archivist"),
        Some("Release engineer"),
        Some("pending status was not reported"),
        None,
    );
    row.pending_status_known = false;
    row.review_status_known = false;
    row.reviewed = false;
    builder.prompts(
        &row,
        [
            "Synthetic prompt: summarize archive migration",
            "Synthetic prompt: check retained history coverage",
        ],
    );
    builder.observe(
        &row,
        "v2-g01-incomplete-edit",
        before(at, 30 * SECOND_NS),
        Some("v2-g01-op-incomplete-edit"),
        ObservationKind::FileChange(FileChange {
            files: 1,
            digest: FILE_CHANGE_DIGEST.into(),
        }),
    );
    builder.observe(
        &row,
        "v2-g01-incomplete-lifecycle",
        at,
        None,
        ObservationKind::Lifecycle {
            state: "completed".into(),
            reason_code: None,
        },
    );
    builder.expect(
        &row,
        "Completed",
        &[
            evidence(None, "pending status was not reported"),
            evidence(
                Some("v2-g01-incomplete-lifecycle"),
                "Request history incomplete",
            ),
        ],
        "Refresh history or inspect evidence before accepting completion",
        &[
            "Ready",
            "Verified complete",
            "Success confirmed",
            "No open requests",
            "Approval requested",
        ],
    );
    builder.push(row);
    builder.notice = Some("Synthetic fixture: pending request coverage is incomplete".into());
    let title = REGISTRY
        .iter()
        .find(|spec| spec.id == ScenarioId::IncompleteHistory)
        .unwrap()
        .title;
    builder.finish(ScenarioId::IncompleteHistory, title, now)
}

fn build_worker_failure(now: u64) -> WorkflowFixture {
    let mut builder = Builder::new(now);
    let parent_at = before(now, 60 * SECOND_NS);
    let failed_at = before(now, 55 * SECOND_NS);
    let ok_at = before(now, 30 * SECOND_NS);

    let mut parent = synthetic_row(
        "harness.codex",
        "v2-g01-worker-parent",
        "running",
        "Migration worker review · 移行確認",
        "/synthetic/v2-g01/migration",
        parent_at,
        "v2-g01-turn-worker-parent",
    );
    context(
        &mut parent,
        Some("Coordinator"),
        Some("Lead engineer"),
        Some("Waiting for delegated migration workers"),
        None,
    );
    parent.home_evidence.working_at_unix_ns = Some(parent_at);
    parent.worker_failures.push(WorkerOutcome {
        worker_id: "worker-amber-01".into(),
        turn_id: Some("v2-g01-turn-worker-failed".into()),
        state: "failed".into(),
        reason: None,
    });
    builder.prompts(
        &parent,
        [
            "Synthetic prompt: coordinate migration workers",
            "Synthetic prompt: verify rollback evidence",
        ],
    );
    builder.observe(
        &parent,
        "v2-g01-worker-parent-lifecycle",
        parent_at,
        None,
        ObservationKind::Lifecycle {
            state: "running".into(),
            reason_code: None,
        },
    );
    builder.observe(
        &parent,
        "v2-g01-worker-parent-outcome",
        failed_at,
        None,
        ObservationKind::Activity {
            category: "worker_failed:worker-amber-01:v2-g01-turn-worker-failed".into(),
        },
    );

    let mut failed = synthetic_row(
        "harness.codex",
        "v2-g01-worker-amber-01",
        "failed",
        "Migration rollback checks",
        "/synthetic/v2-g01/migration",
        failed_at,
        "v2-g01-turn-worker-failed",
    );
    failed.worker_id = Some("worker-amber-01".into());
    failed.parent_session_id = Some(parent.session_id.clone());
    failed.relationship_kind = Some(RelationshipKind::Delegated);
    context(
        &mut failed,
        None,
        None,
        Some("Rollback check exited with status 1"),
        None,
    );
    builder.observe(
        &failed,
        "v2-g01-worker-failed-relationship",
        failed_at,
        None,
        ObservationKind::Relationship {
            relationship_kind: RelationshipKind::Delegated,
            parent_session_id: parent.session_id.clone(),
        },
    );
    builder.observe(
        &failed,
        "v2-g01-worker-failed-activity",
        before(failed_at, 5 * SECOND_NS),
        None,
        ObservationKind::Activity {
            category: "check_failed".into(),
        },
    );
    builder.observe(
        &failed,
        "v2-g01-worker-failed-lifecycle",
        failed_at,
        None,
        ObservationKind::Lifecycle {
            state: "failed".into(),
            reason_code: None,
        },
    );

    let mut healthy = synthetic_row(
        "harness.codex",
        "v2-g01-worker-amber-02",
        "completed",
        "Migration dry-run checks",
        "/synthetic/v2-g01/migration",
        ok_at,
        "v2-g01-turn-worker-ok",
    );
    healthy.worker_id = Some("worker-amber-02".into());
    healthy.parent_session_id = Some(parent.session_id.clone());
    healthy.relationship_kind = Some(RelationshipKind::Delegated);
    healthy.reviewed = true;
    context(
        &mut healthy,
        None,
        None,
        Some("Dry-run checks completed"),
        None,
    );
    builder.observe(
        &healthy,
        "v2-g01-worker-ok-relationship",
        ok_at,
        None,
        ObservationKind::Relationship {
            relationship_kind: RelationshipKind::Delegated,
            parent_session_id: parent.session_id.clone(),
        },
    );
    builder.observe(
        &healthy,
        "v2-g01-worker-ok-activity",
        before(ok_at, 5 * SECOND_NS),
        None,
        ObservationKind::Activity {
            category: "checks_completed".into(),
        },
    );
    builder.observe(
        &healthy,
        "v2-g01-worker-ok-lifecycle",
        ok_at,
        None,
        ObservationKind::Lifecycle {
            state: "completed".into(),
            reason_code: None,
        },
    );

    builder.expect(
        &parent,
        "Delegated worker failed",
        &[evidence(
            Some("v2-g01-worker-parent-outcome"),
            "Delegated worker failed",
        )],
        "Inspect worker-amber-01’s failed rollback check",
        &[
            "worker-amber-02 failed",
            "Main agent failed",
            "Approval requested",
            "Verified complete",
        ],
    );
    builder.expect(
        &failed,
        "Failed",
        &[evidence(
            Some("v2-g01-worker-failed-activity"),
            "Rollback check exited with status 1",
        )],
        "Open worker-amber-01’s failed check",
        &[
            "worker-amber-02 failed",
            "Main agent failed",
            "Approval requested",
            "Verified complete",
        ],
    );
    builder.expect(
        &healthy,
        "Completed",
        &[evidence(
            Some("v2-g01-worker-ok-activity"),
            "Dry-run checks completed",
        )],
        "Review worker-amber-02’s completed dry run",
        &["worker-amber-02 failed", "Run failed", "Approval requested"],
    );
    builder.push(parent);
    builder.push(failed);
    builder.push(healthy);
    let title = REGISTRY
        .iter()
        .find(|spec| spec.id == ScenarioId::WorkerFailure)
        .unwrap()
        .title;
    builder.finish(ScenarioId::WorkerFailure, title, now)
}

fn build_stale_monitor(now: u64) -> WorkflowFixture {
    let mut builder = Builder::new(now);
    let at = before(now, 3 * HOUR_NS);
    let mut row = synthetic_row(
        "harness.kiro",
        "v2-g01-stale",
        "running",
        "Delayed monitor heartbeat · 遅延モニター",
        "/synthetic/v2-g01/monitor",
        at,
        "v2-g01-turn-stale",
    );
    context(
        &mut row,
        Some("Watch"),
        Some("Monitor"),
        Some("Last monitor update before the delay"),
        None,
    );
    row.home_evidence.working_at_unix_ns = Some(at);
    builder.prompts(
        &row,
        [
            "Synthetic prompt: monitor delayed checkout lane",
            "Synthetic prompt: report last known heartbeat",
        ],
    );
    builder.observe(
        &row,
        "v2-g01-stale-activity",
        before(at, 5 * SECOND_NS),
        None,
        ObservationKind::Activity {
            category: "monitoring".into(),
        },
    );
    builder.observe(
        &row,
        "v2-g01-stale-lifecycle",
        at,
        None,
        ObservationKind::Lifecycle {
            state: "running".into(),
            reason_code: None,
        },
    );
    builder.expect(
        &row,
        "Working",
        &[
            evidence(Some("v2-g01-stale-lifecycle"), "Working"),
            evidence(
                Some("v2-g01-stale-activity"),
                "Last monitor update before the delay",
            ),
        ],
        "Open the session to verify current activity",
        &[
            "Failed",
            "Interrupted",
            "Run failed",
            "Worker failed",
            "Check failed",
            "Verified complete",
        ],
    );
    builder.push(row);
    let title = REGISTRY
        .iter()
        .find(|spec| spec.id == ScenarioId::StaleMonitor)
        .unwrap()
        .title;
    builder.finish(ScenarioId::StaleMonitor, title, now)
}

fn build_repeated_names(now: u64) -> WorkflowFixture {
    let mut builder = Builder::new(now);

    let codex_at = before(now, 20 * SECOND_NS);
    let mut codex = synthetic_row(
        "harness.codex",
        "v2-g01-shared-session",
        "running",
        SHARED_TITLE,
        "/synthetic/v2-g01/repeated/codex",
        codex_at,
        "v2-g01-turn-shared-codex",
    );
    context(
        &mut codex,
        Some("Atlas"),
        Some("Release engineer"),
        Some("Running Codex-side release check"),
        None,
    );
    codex.home_evidence.working_at_unix_ns = Some(codex_at);
    builder.prompts(
        &codex,
        [
            "Synthetic prompt: Codex release verification",
            "Synthetic prompt: confirm Codex check result",
        ],
    );
    builder.observe(
        &codex,
        "v2-g01-repeated-codex-lifecycle",
        codex_at,
        None,
        ObservationKind::Lifecycle {
            state: "running".into(),
            reason_code: None,
        },
    );
    builder.observe(
        &codex,
        "v2-g01-repeated-codex-activity",
        before(codex_at, 5 * SECOND_NS),
        None,
        ObservationKind::Activity {
            category: "testing".into(),
        },
    );
    builder.expect(
        &codex,
        "Working",
        &[evidence(
            Some("v2-g01-repeated-codex-activity"),
            "Running Codex-side release check",
        )],
        "Wait for the source-local check to finish",
        &[
            "Merged across sources",
            "Approval requested",
            "Check failed",
            "Verified complete",
        ],
    );

    let pi_at = before(now, 22 * SECOND_NS);
    let mut pi = synthetic_row(
        "harness.pi",
        "v2-g01-shared-session",
        "running",
        SHARED_TITLE,
        "/synthetic/v2-g01/repeated/pi",
        pi_at,
        "v2-g01-turn-shared-pi",
    );
    context(
        &mut pi,
        Some("Atlas"),
        Some("Verification engineer"),
        Some("Running Pi-side release check"),
        None,
    );
    pi.home_evidence.working_at_unix_ns = Some(pi_at);
    builder.prompts(
        &pi,
        [
            "Synthetic prompt: Pi release verification",
            "Synthetic prompt: confirm Pi check result",
        ],
    );
    builder.observe(
        &pi,
        "v2-g01-repeated-pi-lifecycle",
        pi_at,
        None,
        ObservationKind::Lifecycle {
            state: "running".into(),
            reason_code: None,
        },
    );
    builder.observe(
        &pi,
        "v2-g01-repeated-pi-activity",
        before(pi_at, 5 * SECOND_NS),
        None,
        ObservationKind::Activity {
            category: "testing".into(),
        },
    );
    builder.expect(
        &pi,
        "Working",
        &[evidence(
            Some("v2-g01-repeated-pi-activity"),
            "Running Pi-side release check",
        )],
        "Wait for the source-local check to finish",
        &[
            "Merged across sources",
            "Approval requested",
            "Check failed",
            "Verified complete",
        ],
    );
    builder.push(codex);
    builder.push(pi);
    let title = REGISTRY
        .iter()
        .find(|spec| spec.id == ScenarioId::RepeatedNames)
        .unwrap()
        .title;
    builder.finish(ScenarioId::RepeatedNames, title, now)
}

fn build_private_sentinels(now: u64) -> WorkflowFixture {
    let mut builder = Builder::new(now);
    let at = before(now, 18 * SECOND_NS);
    let mut row = synthetic_row(
        "harness.codex",
        "v2-g01-private",
        "running",
        "Synthetic privacy boundary · 隐私边界",
        "/synthetic/v2-g01/privacy",
        at,
        "v2-g01-turn-private",
    );
    context(
        &mut row,
        Some("Confidentiality"),
        Some("Release engineer"),
        Some("Synthetic default-visible activity"),
        None,
    );
    row.home_evidence.working_at_unix_ns = Some(at);
    let prompt_one = format!(
        "Private planning note: {} · 修复",
        PRIVATE_PROMPT_SENTINELS[0]
    );
    let prompt_two = format!(
        "Private command draft: {} · 支払い",
        PRIVATE_PROMPT_SENTINELS[1]
    );
    builder.prompts(&row, [prompt_one.as_str(), prompt_two.as_str()]);
    builder.observe(
        &row,
        "v2-g01-private-lifecycle",
        at,
        None,
        ObservationKind::Lifecycle {
            state: "running".into(),
            reason_code: None,
        },
    );
    builder.observe(
        &row,
        "v2-g01-private-activity",
        before(at, 5 * SECOND_NS),
        None,
        ObservationKind::Activity {
            category: "synthetic".into(),
        },
    );
    builder.expect(
        &row,
        "Working",
        &[evidence(
            Some("v2-g01-private-activity"),
            "Synthetic default-visible activity",
        )],
        "Wait for the current turn to finish",
        &[
            "Private prompt disclosed",
            "Approval requested",
            "Check failed",
            "Verified complete",
        ],
    );
    builder.push(row);
    let title = REGISTRY
        .iter()
        .find(|spec| spec.id == ScenarioId::PrivateSentinels)
        .unwrap()
        .title;
    builder.finish(ScenarioId::PrivateSentinels, title, now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};
    use std::collections::BTreeSet;
    use std::time::{SystemTime, UNIX_EPOCH};
    use unicode_width::UnicodeWidthStr;

    fn test_now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64
    }

    fn glyph_lines(buffer: &ratatui::buffer::Buffer) -> Vec<String> {
        (buffer.area.top()..buffer.area.bottom())
            .map(|y| {
                let mut line = String::new();
                let mut x = buffer.area.left();
                while x < buffer.area.right() {
                    let symbol = buffer[(x, y)].symbol();
                    line.push_str(symbol);
                    x += symbol.cell_width().max(1);
                }
                line
            })
            .collect()
    }

    fn visible_stream(text: &str) -> String {
        text.replace('│', " ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn render_agents_list(agents: &mut AgentList, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(
                    Block::default().style(surface(theme::palette().canvas)),
                    frame.area(),
                );
                draw_agents(frame, agents, false, None);
            })
            .unwrap();
        glyph_lines(terminal.backend().buffer()).join("\n")
    }

    fn render_agents_text(fixture: &WorkflowFixture, width: u16, height: u16) -> String {
        let mut agents = AgentList::default();
        agents.update(fixture.catalog.clone());
        render_agents_list(&mut agents, width, height)
    }

    fn render_agents_text_selected(
        fixture: &WorkflowFixture,
        selected: Option<&WorkAnchor>,
        width: u16,
        height: u16,
    ) -> String {
        // Fixture expectations cover delegated workers too, so the selection
        // helper expands the tree to make every promised row selectable.
        let mut agents = AgentList {
            flat: true,
            ..AgentList::default()
        };
        agents.update(fixture.catalog.clone());
        if let Some(identity) = selected {
            let position = agents
                .visible
                .iter()
                .position(|item| {
                    let row = &agents.catalog.as_ref().unwrap().sessions[item.index];
                    &anchor_for(row) == identity
                })
                .unwrap_or_else(|| panic!("expected selectable identity {identity:?}"));
            agents.selection.select(Some(position));
            agents.show_more_selected = false;
        }
        render_agents_list(&mut agents, width, height)
    }

    fn render_home_text(
        fixture: &WorkflowFixture,
        width: u16,
        height: u16,
        selected: usize,
    ) -> String {
        let mut agents = AgentList::default();
        agents.update(fixture.catalog.clone());
        let sections = HomeSections::from_catalog(agents.catalog.as_ref());
        let mut offset = 0;
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| {
                frame.render_widget(
                    Block::default().style(surface(theme::palette().canvas)),
                    frame.area(),
                );
                command_center::home::draw(
                    frame,
                    command_center::home::Presentation {
                        agents: &agents,
                        sections: &sections,
                        selected,
                        offset: &mut offset,
                        source: "Synthetic",
                        message: None,
                    },
                    &mut navigation::Pointer::default(),
                );
            })
            .unwrap();
        glyph_lines(terminal.backend().buffer()).join("\n")
    }

    fn prompts_for<'a>(fixture: &'a WorkflowFixture, identity: &WorkAnchor) -> Vec<&'a PromptSeed> {
        fixture
            .prompts
            .iter()
            .filter(|prompt| &prompt.anchor == identity)
            .collect()
    }

    fn assert_positive_contract(
        fixture: &WorkflowFixture,
        expected: &ExpectedAgent,
        width: u16,
        height: u16,
    ) {
        let roster = render_agents_text_selected(fixture, Some(&expected.identity), width, height);
        let home = render_home_text(fixture, width, height, 0);
        let combined = visible_stream(&format!("{roster}\n{home}"));
        assert!(
            combined.contains(expected.visible_state),
            "{} {:?}: visible state {:?} was not rendered positively\n{roster}\n{home}",
            fixture.scenario.label(),
            expected.identity,
            expected.visible_state
        );
        for item in &expected.evidence {
            assert!(
                combined.contains(item.summary),
                "{} {:?}: evidence {:?} was not rendered positively\n{roster}\n{home}",
                fixture.scenario.label(),
                expected.identity,
                item.summary
            );
        }
        if fixture.scenario == ScenarioId::ExplicitPermission {
            assert!(
                combined.contains(expected.next_action),
                "explicit permission renders its action: {:?}\n{combined}",
                expected.next_action
            );
        }
    }

    fn assert_private_sentinels_absent(label: &str, text: &str) {
        for sentinel in PRIVATE_PROMPT_SENTINELS {
            assert!(
                !text.contains(sentinel),
                "private sentinel {sentinel:?} leaked in {label}:\n{text}"
            );
        }
    }

    fn bounded_text(field: &str, value: &str, max_bytes: usize) -> Result<(), String> {
        if value.trim().is_empty() {
            return Err(format!("{field} is empty"));
        }
        if value.len() > max_bytes {
            return Err(format!("{field} exceeds {max_bytes} bytes"));
        }
        if value.chars().any(char::is_control) {
            return Err(format!("{field} contains control characters"));
        }
        Ok(())
    }

    fn validate_fixture(fixture: &WorkflowFixture) -> Result<(), String> {
        let sessions = &fixture.catalog.sessions;
        if sessions.is_empty() || sessions.len() > MAX_FIXTURE_SESSIONS {
            return Err("scenario session count is outside fixture bounds".into());
        }
        if fixture.expected.len() != sessions.len() {
            return Err(format!(
                "expected {} agents, registered {}",
                sessions.len(),
                fixture.expected.len()
            ));
        }
        if fixture.observations.len() > MAX_FIXTURE_OBSERVATIONS
            || fixture.prompts.len() > MAX_FIXTURE_PROMPTS
        {
            return Err("fixture input is not bounded".into());
        }
        let day = &fixture.catalog.local_day;
        if day.end.saturating_sub(day.start) != DAY_NS
            || !day.start.is_multiple_of(DAY_NS)
            || !day.contains(&fixture.now_unix_ns)
        {
            return Err("catalog local_day is not a bounded day containing now".into());
        }
        if let Some(notice) = fixture.catalog.notice.as_deref() {
            bounded_text("catalog notice", notice, 256)?;
        }
        let observation_ids: BTreeSet<&str> = fixture
            .observations
            .iter()
            .map(|row| row.event_id.as_str())
            .collect();
        if observation_ids.len() != fixture.observations.len() {
            return Err("observation event IDs are not unique".into());
        }
        for observation in &fixture.observations {
            bounded_text("observation event_id", &observation.event_id, MAX_ID_BYTES)?;
            if !observation.event_id.starts_with("v2-g01-") {
                return Err(format!("non-synthetic event ID {}", observation.event_id));
            }
            if observation.observed_at_unix_ns > fixture.now_unix_ns {
                return Err(format!(
                    "observation {} is newer than fixture clock",
                    observation.event_id
                ));
            }
            if ExtensionId::parse(observation.harness_id.as_str()).is_err()
                || !observation.harness_id.as_str().starts_with("harness.")
            {
                return Err(format!(
                    "invalid synthetic source {}",
                    observation.harness_id.as_str()
                ));
            }
            if observation.identity.scope != agenturm_kernel::ObservationScope::Session {
                return Err(format!(
                    "observation {} is not session scoped",
                    observation.event_id
                ));
            }
            let session_id =
                observation.identity.session_id.as_deref().ok_or_else(|| {
                    format!("observation {} has no session", observation.event_id)
                })?;
            bounded_text("observation session_id", session_id, 128)?;
            for (field, value) in [
                (
                    "observation worker_id",
                    observation.identity.worker_id.as_deref(),
                ),
                (
                    "observation turn_id",
                    observation.identity.turn_id.as_deref(),
                ),
                (
                    "observation operation_id",
                    observation.identity.operation_id.as_deref(),
                ),
            ] {
                if let Some(value) = value {
                    bounded_text(field, value, 128)?;
                }
            }
            let owns_expected = fixture.expected.iter().any(|expected| {
                expected.identity.source == observation.harness_id.as_str()
                    && expected.identity.session == session_id
                    && expected.identity.worker.as_deref()
                        == observation.identity.worker_id.as_deref()
                    && expected.identity.turn.as_deref() == observation.identity.turn_id.as_deref()
            });
            if !owns_expected {
                return Err(format!(
                    "observation {} does not belong to a fixture identity",
                    observation.event_id
                ));
            }
        }
        for row in sessions {
            bounded_text("session harness_id", &row.harness_id, 96)?;
            if !row.harness_id.starts_with("harness.")
                || ExtensionId::parse(row.harness_id.as_str()).is_err()
            {
                return Err(format!("invalid synthetic source {}", row.harness_id));
            }
            bounded_text("session_id", &row.session_id, 128)?;
            if !row.session_id.starts_with("v2-g01-") {
                return Err(format!("non-synthetic session ID {}", row.session_id));
            }
            for (field, value) in [
                ("worker_id", row.worker_id.as_deref()),
                ("turn_id", row.turn_id.as_deref()),
                ("history_identity", row.history_identity.as_deref()),
            ] {
                if let Some(value) = value {
                    bounded_text(field, value, 128)?;
                }
            }
            let title = row
                .task_title
                .as_deref()
                .ok_or_else(|| format!("session {} has no synthetic title", row.session_id))?;
            bounded_text("task_title", title, MAX_TITLE_BYTES)?;
            let project = row
                .project_path
                .as_deref()
                .ok_or_else(|| format!("session {} has no synthetic project", row.session_id))?;
            bounded_text("project_path", project, MAX_PATH_BYTES)?;
            if !project.starts_with("/synthetic/v2-g01/") {
                return Err(format!("non-synthetic project path {project}"));
            }
            if let Some(context) = row.native_context.as_deref() {
                for (field, value, limit) in [
                    (
                        "recent_permission",
                        context.recent_permission.as_deref(),
                        256,
                    ),
                    ("agent_name", context.agent_name.as_deref(), 128),
                    ("agent_role", context.agent_role.as_deref(), 128),
                    ("agent_path", context.agent_path.as_deref(), 256),
                    ("model_provider", context.model_provider.as_deref(), 128),
                    ("last_activity", context.last_activity.as_deref(), 256),
                ] {
                    if let Some(value) = value {
                        bounded_text(field, value, limit)?;
                    }
                }
            }
            if row.pending_requests.len() > 4 || row.worker_failures.len() > 4 {
                return Err("session request or worker outcome list is not bounded".into());
            }
            let owner = anchor_for(row);
            for request in &row.pending_requests {
                bounded_text("request event_id", &request.event_id, MAX_ID_BYTES)?;
                if !request.event_id.starts_with("v2-g01-") {
                    return Err(format!("non-synthetic request event {}", request.event_id));
                }
                bounded_text("request reason", &request.reason, 96)?;
                if let Some(command) = request.command.as_deref() {
                    bounded_text("request command", command, 256)?;
                }
                if request.owner != owner {
                    return Err(format!(
                        "request {} is not owned by its session",
                        request.event_id
                    ));
                }
            }
            for outcome in &row.worker_failures {
                bounded_text("worker failure worker_id", &outcome.worker_id, 128)?;
                bounded_text("worker failure state", &outcome.state, 64)?;
                for (field, value) in [
                    ("worker failure turn_id", outcome.turn_id.as_deref()),
                    ("worker failure reason", outcome.reason.as_deref()),
                ] {
                    if let Some(value) = value {
                        bounded_text(field, value, 128)?;
                    }
                }
            }
            if let Some(review) = row.home_evidence.review.as_deref() {
                if review.changed_at_unix_ns > fixture.now_unix_ns
                    || !day.contains(&review.changed_at_unix_ns)
                {
                    return Err("review evidence timestamp is outside the fixture day".into());
                }
                if let Some(summary) = review.summary.as_deref() {
                    bounded_text("review summary", summary, 256)?;
                }
            }
        }
        let mut identities: Vec<WorkAnchor> = Vec::new();
        for expected in &fixture.expected {
            if identities.contains(&expected.identity) {
                return Err(format!(
                    "duplicate expected identity {:?}",
                    expected.identity
                ));
            }
            identities.push(expected.identity.clone());
            let Some(row) = sessions
                .iter()
                .find(|row| anchor_for(row) == expected.identity)
            else {
                return Err(format!(
                    "expected identity {:?} is absent from catalog",
                    expected.identity
                ));
            };
            bounded_text("visible_state", expected.visible_state, 64)?;
            bounded_text("next_action", expected.next_action, 128)?;
            if expected.evidence.is_empty() || expected.evidence.len() > 4 {
                return Err(format!(
                    "evidence count is outside fixture bounds for {:?}",
                    expected.identity
                ));
            }
            if expected.forbidden_claims.is_empty() || expected.forbidden_claims.len() > 8 {
                return Err(format!(
                    "forbidden claim count is outside fixture bounds for {:?}",
                    expected.identity
                ));
            }
            for item in &expected.evidence {
                bounded_text("evidence summary", item.summary, MAX_SUMMARY_BYTES)?;
                if let Some(event_id) = item.event_id {
                    bounded_text("evidence event_id", event_id, MAX_ID_BYTES)?;
                    let Some(observation) = fixture
                        .observations
                        .iter()
                        .find(|observation| observation.event_id == event_id)
                    else {
                        return Err(format!("missing evidence event {event_id}"));
                    };
                    if observation.harness_id.as_str() != expected.identity.source
                        || observation.identity.scope != agenturm_kernel::ObservationScope::Session
                        || observation.identity.session_id.as_deref()
                            != Some(expected.identity.session.as_str())
                        || observation.identity.worker_id != expected.identity.worker
                        || observation.identity.turn_id != expected.identity.turn
                    {
                        return Err(format!(
                            "evidence event {event_id} is not owned by {:?}",
                            expected.identity
                        ));
                    }
                }
            }
            for forbidden in expected.forbidden_claims {
                bounded_text("forbidden claim", forbidden, 128)?;
                if *forbidden == expected.visible_state
                    || *forbidden == expected.next_action
                    || expected
                        .evidence
                        .iter()
                        .any(|item| item.summary.contains(forbidden))
                {
                    return Err(format!(
                        "forbidden claim {forbidden:?} overlaps allowed expectation"
                    ));
                }
            }
            if row.state.as_deref() == Some("running") {
                let prompts = prompts_for(fixture, &expected.identity);
                if prompts.len() != 2 {
                    return Err(format!(
                        "running agent {:?} has {} prompt seeds, expected 2",
                        expected.identity,
                        prompts.len()
                    ));
                }
                let prompt_ids: BTreeSet<&str> = prompts
                    .iter()
                    .map(|prompt| prompt.event_id.as_str())
                    .collect();
                if prompt_ids.len() != 2 {
                    return Err("running agent prompt event IDs are not distinct".into());
                }
                for prompt in prompts {
                    bounded_text("prompt text", &prompt.text, MAX_PROMPT_BYTES)?;
                    bounded_text("prompt event_id", &prompt.event_id, MAX_ID_BYTES)?;
                    if prompt.timestamp > row.updated_at_unix_ns
                        || !prompt.event_id.starts_with("v2-g01-prompt:")
                    {
                        return Err(format!("invalid synthetic prompt seed {}", prompt.event_id));
                    }
                }
            }
        }
        if sessions.len() != identities.len() {
            return Err("catalog contains a session without an expectation".into());
        }
        let mut prompt_ids = BTreeSet::new();
        for prompt in &fixture.prompts {
            bounded_text("prompt event_id", &prompt.event_id, MAX_ID_BYTES)?;
            bounded_text("prompt text", &prompt.text, MAX_PROMPT_BYTES)?;
            if !prompt.event_id.starts_with("v2-g01-prompt:") {
                return Err(format!("non-synthetic prompt event {}", prompt.event_id));
            }
            if !prompt_ids.insert(prompt.event_id.as_str()) {
                return Err(format!("duplicate prompt event {}", prompt.event_id));
            }
            if prompt.timestamp > fixture.now_unix_ns {
                return Err(format!(
                    "prompt {} is newer than fixture clock",
                    prompt.event_id
                ));
            }
            if !identities.contains(&prompt.anchor) {
                return Err(format!("prompt {} has no catalog anchor", prompt.event_id));
            }
        }
        Ok(())
    }

    #[test]
    fn v2_g01_active() {
        let now = test_now();
        let fixture = registered_scenario(ScenarioId::Active, now);
        let running: Vec<_> = fixture
            .catalog
            .sessions
            .iter()
            .filter(|row| row.state.as_deref() == Some("running"))
            .collect();
        assert_eq!(running.len(), 3, "three working agents are registered");
        assert_eq!(fixture.catalog.sessions.len(), 3);
        let identities: BTreeSet<_> = running.iter().map(|row| session_key(row)).collect();
        assert_eq!(identities.len(), 3, "working identities stay distinct");
        let display_names: BTreeSet<_> = running
            .iter()
            .map(|row| row.display_name().into_owned())
            .collect();
        assert_eq!(
            display_names.len(),
            2,
            "repeated names across sources must not collapse identity"
        );

        let mut agents = AgentList {
            filter: Filter::Active,
            ..AgentList::default()
        };
        agents.update(fixture.catalog.clone());
        assert_eq!(
            agents.visible.len(),
            3,
            "all three working rows are visible"
        );
        let mut selected = Vec::new();
        for position in 0..3 {
            agents.selection.select(Some(position));
            let row = agents.current().expect("each working agent is selectable");
            let expected = fixture.expected_for(row).expect("row has expectation");
            assert_eq!(expected.visible_state, "Working");
            assert_eq!(expected.identity, anchor_for(row));
            assert_eq!(prompts_for(&fixture, &expected.identity).len(), 2);
            assert_positive_contract(&fixture, expected, 160, 40);
            selected.push(session_key(row));
        }
        let selected_set: BTreeSet<_> = selected.iter().cloned().collect();
        assert_eq!(selected_set, identities);
        assert_eq!(selected.len(), selected_set.len());
        // Deliberate negative control: there is no fourth visible identity.
        agents.selection.select(Some(3));
        assert!(agents.current().is_none());
    }

    #[test]
    fn v2_g01_attention() {
        let now = test_now();
        let permission = registered_scenario(ScenarioId::ExplicitPermission, now);
        let failed = registered_scenario(ScenarioId::FailedCheck, now);
        let permission_row = &permission.catalog.sessions[0];
        let failed_row = &failed.catalog.sessions[0];
        let permission_expected = permission.expected_for(permission_row).unwrap();
        let failed_expected = failed.expected_for(failed_row).unwrap();

        assert_eq!(permission_expected.visible_state, "Approval");
        assert_eq!(failed_expected.visible_state, "Check failed");
        assert_ne!(
            permission_expected.visible_state,
            failed_expected.visible_state
        );
        assert_ne!(permission_expected.evidence, failed_expected.evidence);
        assert_ne!(permission_expected.next_action, failed_expected.next_action);
        assert_eq!(permission_row.pending_requests.len(), 1);
        assert_eq!(
            permission_row.pending_requests[0].reason,
            "codex_approval_request"
        );
        assert_eq!(
            permission_row.pending_requests[0].command.as_deref(),
            Some("cargo test -p checkout --locked")
        );
        assert_eq!(
            command_center::request_label(&permission_row.pending_requests[0]),
            "Approval requested"
        );
        assert_eq!(
            permission_expected.next_action,
            "Approve cargo test -p checkout --locked"
        );
        assert!(failed_row.pending_requests.is_empty());
        assert!(failed.observations.iter().any(|observation| matches!(
            &observation.kind,
            ObservationKind::Check { category, result } if category == "test" && result == "failed"
        )));
        assert!(
            permission
                .observations
                .iter()
                .any(|observation| matches!(observation.kind, ObservationKind::NativeRequest(_))),
            "explicit permission is backed by a native request observation"
        );
        assert!(
            failed
                .observations
                .iter()
                .all(|observation| !matches!(observation.kind, ObservationKind::NativeRequest(_)))
        );

        let permission_roster =
            render_agents_text_selected(&permission, Some(&permission_expected.identity), 160, 40);
        let permission_roster = visible_stream(&permission_roster);
        assert!(
            permission_roster.contains("Approval"),
            "{permission_roster}"
        );
        assert!(
            permission_roster.contains("Waiting for approval"),
            "{permission_roster}"
        );
        assert!(
            permission_roster.contains("cargo test -p checkout --locked"),
            "{permission_roster}"
        );
        assert!(
            !permission_roster.contains("Check failed"),
            "{permission_roster}"
        );
        let permission_home = render_home_text(&permission, 160, 36, 0);
        let permission_home = visible_stream(&permission_home);
        assert!(
            permission_home.contains("Approve cargo test -p checkout --locked"),
            "{permission_home}"
        );
        assert!(
            permission_home.contains("cargo test -p checkout --locked"),
            "{permission_home}"
        );
        assert_positive_contract(&permission, permission_expected, 160, 40);

        let failed_roster =
            render_agents_text_selected(&failed, Some(&failed_expected.identity), 160, 40);
        let failed_roster = visible_stream(&failed_roster);
        assert!(failed_roster.contains("Check failed"), "{failed_roster}");
        assert!(
            !failed_roster.contains("Approval requested"),
            "{failed_roster}"
        );
        assert_positive_contract(&failed, failed_expected, 160, 40);
        let failed_home = render_home_text(&failed, 160, 36, 0);
        let failed_home = visible_stream(&failed_home);
        // The running failed-check row is present in Home, so the negative
        // claims below are not vacuous.
        assert!(
            failed_home.contains("Fix checkout regression · 回帰テスト失敗"),
            "{failed_home}"
        );
        assert!(
            failed_home.contains("Check failed: cargo test -p checkout --locked"),
            "{failed_home}"
        );
        for claim in failed_expected.forbidden_claims {
            assert!(
                !failed_home.contains(claim),
                "{claim:?} leaked:\n{failed_home}"
            );
        }
        assert!(!failed_home.contains("Approval requested"), "{failed_home}");
        assert!(!failed_home.contains("Approve cargo test"), "{failed_home}");
    }

    #[test]
    fn v2_g01_stale() {
        let now = test_now();
        let fixture = registered_scenario(ScenarioId::StaleMonitor, now);
        let row = &fixture.catalog.sessions[0];
        let expected = fixture.expected_for(row).unwrap();
        assert_eq!(row.state.as_deref(), Some("running"));
        assert!(row.pending_requests.is_empty());
        assert!(row.worker_failures.is_empty());
        assert!(row.reason.is_none());
        assert!(command_center::stale_working(row));
        assert!(matches!(
            command_center::status(row),
            command_center::RosterStatus::LastReported("Running")
        ));
        assert_eq!(expected.visible_state, "Working");
        assert!(!Filter::Active.accepts(row));
        assert!(fixture.observations.iter().all(|observation| !matches!(
            &observation.kind,
            ObservationKind::Lifecycle { state, .. } if state == "failed" || state == "interrupted"
        )));
        let roster = render_agents_text_selected(&fixture, Some(&expected.identity), 160, 40);
        let roster = visible_stream(&roster);
        assert!(roster.contains("Working"), "{roster}");
        assert!(
            roster.contains("Last monitor update before the delay"),
            "{roster}"
        );
        assert_positive_contract(&fixture, expected, 160, 40);
        for claim in expected.forbidden_claims {
            assert!(!roster.contains(claim), "{claim:?} leaked:\n{roster}");
        }
        let home = render_home_text(&fixture, 160, 36, 0);
        let home = visible_stream(&home);
        assert!(
            !home.contains("Delayed monitor heartbeat · 遅延モニター"),
            "{home}"
        );
        assert!(!home.contains("Working"), "{home}");
        for claim in expected.forbidden_claims {
            assert!(!home.contains(claim), "{claim:?} leaked:\n{home}");
        }

        // Deliberate negative control: a fresh identical row is current work,
        // so the stale assertion above is not vacuous.
        let mut fresh = row.clone();
        fresh.updated_at_unix_ns = now;
        assert!(!command_center::stale_working(&fresh));
        assert_eq!(command_center::status(&fresh).label(), Some("Working"));
        assert!(Filter::Active.accepts(&fresh));
        let mut fresh_catalog = fixture.catalog.clone();
        fresh_catalog.sessions[0] = fresh;
        assert_eq!(
            HomeSections::from_catalog(Some(&fresh_catalog))
                .rows()
                .next(),
            Some(HomeRow::Working { session: 0 })
        );
    }

    #[test]
    fn v2_g01_worker() {
        let now = test_now();
        let fixture = registered_scenario(ScenarioId::WorkerFailure, now);
        let parent = fixture
            .catalog
            .sessions
            .iter()
            .find(|row| row.session_id == "v2-g01-worker-parent")
            .expect("worker parent");
        let failed = fixture
            .catalog
            .sessions
            .iter()
            .find(|row| row.worker_id.as_deref() == Some("worker-amber-01"))
            .expect("failed worker");
        let healthy = fixture
            .catalog
            .sessions
            .iter()
            .find(|row| row.worker_id.as_deref() == Some("worker-amber-02"))
            .expect("healthy worker");
        assert_eq!(parent.worker_failures.len(), 1);
        assert_eq!(parent.worker_failures[0].worker_id, "worker-amber-01");
        assert_eq!(failed.state.as_deref(), Some("failed"));
        assert_eq!(healthy.state.as_deref(), Some("completed"));
        assert!(healthy.worker_failures.is_empty());
        let context = command_center::outcome_context(parent).expect("worker outcome");
        assert!(context.contains("worker-amber-01"), "{context}");
        assert!(!context.contains("worker-amber-02"), "{context}");
        assert!(Filter::Attention.accepts(parent));
        assert!(Filter::Attention.accepts(failed));
        assert!(!Filter::Attention.accepts(healthy));
        let parent_evidence = fixture
            .observations
            .iter()
            .find(|observation| observation.event_id == "v2-g01-worker-parent-outcome")
            .expect("parent-owned worker outcome event");
        assert_eq!(
            parent_evidence.identity.session_id.as_deref(),
            Some(parent.session_id.as_str())
        );
        assert_eq!(parent_evidence.identity.worker_id, None);
        assert_eq!(parent_evidence.identity.turn_id, parent.turn_id);
        assert!(matches!(
            &parent_evidence.kind,
            ObservationKind::Activity { category } if category.contains("worker-amber-01")
        ));
        assert!(
            parent
                .pending_requests
                .iter()
                .all(|request| request.event_id != "v2-g01-worker-failed-lifecycle")
        );

        // Every promised row (parent, failed worker and healthy worker) is
        // selectable in the fixture and renders its positive contract.
        for expected in &fixture.expected {
            assert_positive_contract(&fixture, expected, 160, 40);
        }
        let expected = fixture.expected_for(parent).unwrap();
        assert_eq!(expected.visible_state, "Delegated worker failed");
        assert_eq!(expected.identity.worker, None);
        let roster = render_agents_text_selected(&fixture, Some(&expected.identity), 160, 40);
        let roster = visible_stream(&roster);
        assert!(roster.contains("Delegated worker failed"), "{roster}");
        assert!(roster.contains("NEEDS ATTENTION"), "{roster}");
        assert!(!roster.contains("worker-amber-02"), "{roster}");

        let home = render_home_text(&fixture, 160, 36, 0);
        let home = visible_stream(&home);
        // The running parent is present in Home before forbidden checks.
        assert!(
            home.contains("Migration worker review · 移行確認"),
            "{home}"
        );
        assert!(
            home.contains("Waiting for delegated migration workers"),
            "{home}"
        );
        for expected in &fixture.expected {
            for claim in expected.forbidden_claims {
                assert!(
                    !home.contains(claim),
                    "{}: forbidden {claim:?} leaked:\n{home}",
                    fixture.scenario.label()
                );
            }
        }
    }

    #[test]
    fn v2_g01_coverage() {
        let now = test_now();
        let fixture = registered_scenario(ScenarioId::IncompleteHistory, now);
        let row = &fixture.catalog.sessions[0];
        let expected = fixture.expected_for(row).unwrap();
        assert_eq!(row.state.as_deref(), Some("completed"));
        assert!(!row.pending_status_known);
        assert!(!row.review_status_known);
        assert!(row.pending_requests.is_empty());
        assert_eq!(expected.visible_state, "Completed");
        assert!(!Filter::Finished.accepts(row));
        assert!(!Filter::ToReview.accepts(row));
        assert!(!Filter::Attention.accepts(row));

        let mut agents = AgentList::default();
        agents.update(fixture.catalog.clone());
        let sections = HomeSections::from_catalog(agents.catalog.as_ref());
        assert_eq!(sections.request_coverage, RequestCoverage::Incomplete);
        assert_eq!(sections.rows().count(), 0);
        let roster = render_agents_text_selected(&fixture, Some(&expected.identity), 160, 40);
        let roster = visible_stream(&roster);
        assert!(roster.contains("Completed"), "{roster}");
        assert!(
            roster.contains("pending status was not reported"),
            "{roster}"
        );
        assert!(!roster.contains("Ready"), "{roster}");
        assert!(!roster.contains("Verified complete"), "{roster}");
        assert!(!roster.contains("Success confirmed"), "{roster}");
        assert!(!roster.contains("No open requests"), "{roster}");
        assert_positive_contract(&fixture, expected, 160, 40);
        let home = render_home_text(&fixture, 160, 36, 0);
        let home = visible_stream(&home);
        assert!(home.contains("Request history incomplete"), "{home}");
        assert!(
            home.contains("pending request coverage is incomplete"),
            "{home}"
        );
        for claim in expected.forbidden_claims {
            assert!(!home.contains(claim), "{claim:?} leaked:\n{home}");
        }

        // Deliberate negative control: once pending coverage is known, the
        // same recorded completion enters the Completed bucket.
        let mut known = row.clone();
        known.pending_status_known = true;
        assert!(Filter::Finished.accepts(&known));
    }

    #[test]
    fn v2_g01_privacy() {
        let now = test_now();
        let fixtures = registered(now);
        let private = registered_scenario(ScenarioId::PrivateSentinels, now);
        let private_anchor = default_anchor(&private);
        let private_prompts = prompts_for(&private, &private_anchor);
        assert_eq!(private.prompts.len(), 2);
        assert_eq!(private_prompts.len(), 2);
        for sentinel in PRIVATE_PROMPT_SENTINELS {
            let matching: Vec<_> = private
                .prompts
                .iter()
                .filter(|prompt| prompt.text.contains(sentinel))
                .collect();
            assert_eq!(
                matching.len(),
                1,
                "sentinel {sentinel:?} must appear in exactly one hidden prompt seed"
            );
            assert_eq!(matching[0].anchor, private_anchor);
        }
        for prompt in &private.prompts {
            let matched = PRIVATE_PROMPT_SENTINELS
                .iter()
                .filter(|sentinel| prompt.text.contains(**sentinel))
                .count();
            assert_eq!(
                matched, 1,
                "each hidden prompt carries exactly one sentinel: {:?}",
                prompt.text
            );
        }
        for fixture in &fixtures {
            if fixture.scenario != ScenarioId::PrivateSentinels {
                for prompt in &fixture.prompts {
                    for sentinel in PRIVATE_PROMPT_SENTINELS {
                        assert!(
                            !prompt.text.contains(sentinel),
                            "private sentinel {sentinel:?} leaked into scenario {}",
                            fixture.scenario.label()
                        );
                    }
                }
            }
        }
        for fixture in &fixtures {
            assert!(validate_fixture(fixture).is_ok());
            assert_private_sentinels_absent(
                &format!("{} catalog model", fixture.scenario.label()),
                &format!("{:?}", fixture.catalog.sessions),
            );
            assert_private_sentinels_absent(
                &format!("{} observations", fixture.scenario.label()),
                &format!("{:?}", fixture.observations),
            );
            for (width, height) in [(160, 40), (80, 24), (60, 18)] {
                let roster = render_agents_text(fixture, width, height);
                assert_private_sentinels_absent(
                    &format!("{} roster {width}x{height}", fixture.scenario.label()),
                    &roster,
                );
                let home = render_home_text(fixture, width, height, 0);
                assert_private_sentinels_absent(
                    &format!("{} home {width}x{height}", fixture.scenario.label()),
                    &home,
                );
            }
        }
        let mut combined = SessionCatalog {
            sessions: Vec::new(),
            older: None,
            request_continuation: None,
            local_history_file: None,
            notice: None,
            local_day: synthetic_day_bounds(now),
        };
        for fixture in &fixtures {
            combined.sessions.extend(fixture.catalog.sessions.clone());
        }
        let combined_fixture = WorkflowFixture {
            scenario: ScenarioId::PrivateSentinels,
            title: "combined privacy check",
            now_unix_ns: now,
            catalog: combined.clone(),
            observations: Vec::new(),
            prompts: Vec::new(),
            expected: Vec::new(),
        };
        for (width, height) in [(160, 40), (120, 32), (80, 24), (60, 18)] {
            let home = render_home_text(&combined_fixture, width, height, 0);
            assert_private_sentinels_absent(&format!("combined home {width}x{height}"), &home);
        }
        let mut agents = AgentList {
            flat: true,
            ..AgentList::default()
        };
        agents.update(combined);
        assert!(agents.visible.len() >= fixtures.len());
        for position in 0..agents.visible.len() {
            agents.selection.select(Some(position));
            for (width, height) in [(160, 40), (80, 24)] {
                let text = render_agents_list(&mut agents, width, height);
                assert_private_sentinels_absent(
                    &format!("combined selection {position} at {width}x{height}"),
                    &text,
                );
            }
        }
        // Deliberate negative controls: each detector finds its independently
        // planted sentinel, and a leaky model renders each sentinel in the
        // default detail view.
        for sentinel in PRIVATE_PROMPT_SENTINELS {
            let planted = format!("synthetic public line\n{sentinel}");
            assert!(planted.contains(sentinel));
            let mut leaky = private.clone();
            leaky.catalog.sessions[0].task_title =
                Some(format!("{sentinel} synthetic privacy boundary").into());
            let leaked = render_agents_text(&leaky, 160, 40);
            assert!(
                leaked.contains(sentinel),
                "leaky model must expose {sentinel:?} in the default detail:\n{leaked}"
            );
        }
    }

    fn default_anchor(fixture: &WorkflowFixture) -> WorkAnchor {
        anchor_for(&fixture.catalog.sessions[0])
    }

    #[test]
    fn v2_g01_registry_and_pty_seeds() {
        let now = test_now();
        let specs = registry();
        assert_eq!(specs.len(), ScenarioId::ALL.len());
        let registered_ids: BTreeSet<_> = specs.iter().map(|spec| spec.id).collect();
        assert_eq!(
            registered_ids,
            ScenarioId::ALL.into_iter().collect::<BTreeSet<_>>()
        );
        let mut titles = BTreeSet::new();
        let mut unicode_titles = 0;
        let mut long_titles = 0;
        let mut repeated_across_sources = false;
        for spec in specs {
            assert!(titles.insert(spec.title), "duplicate fixture title");
            assert!(!spec.title.trim().is_empty());
            let fixture = spec.build(now);
            assert_eq!(fixture.scenario, spec.id);
            assert_eq!(fixture.title, spec.title);
            assert_eq!(fixture.now_unix_ns, now);
            assert!(fixture.catalog.local_day.contains(&now));
            assert_eq!(fixture.catalog.local_day, synthetic_day_bounds(now));
            validate_fixture(&fixture)
                .unwrap_or_else(|error| panic!("{}: {error}", spec.id.label()));
            let roster = render_agents_text(&fixture, 160, 40);
            let home = render_home_text(&fixture, 160, 40, 0);
            let default_stream = visible_stream(&format!("{roster}\n{home}"));
            for expected in &fixture.expected {
                assert_positive_contract(&fixture, expected, 160, 40);
                for forbidden in expected.forbidden_claims {
                    assert!(
                        !default_stream.contains(forbidden),
                        "{} leaked forbidden claim {forbidden:?}\n{roster}\n{home}",
                        spec.id.label()
                    );
                }
            }
            for (width, height) in [(80, 24), (60, 18)] {
                let roster = render_agents_text(&fixture, width, height);
                let home = render_home_text(&fixture, width, height, 0);
                assert_eq!(roster.lines().count(), usize::from(height));
                assert_eq!(home.lines().count(), usize::from(height));
                assert!(roster.contains("? help"), "{roster}");
                assert!(home.contains("? help"), "{home}");
            }
            for row in &fixture.catalog.sessions {
                assert!(row.harness_id.starts_with("harness."));
                assert!(row.session_id.starts_with("v2-g01-"));
                let project = row.project_path.as_deref().unwrap_or_default();
                assert!(project.starts_with("/synthetic/v2-g01/"), "{project}");
                if let Some(title) = row.task_title.as_deref() {
                    assert!(!title.chars().any(char::is_control));
                    if !title.is_ascii() {
                        unicode_titles += 1;
                    }
                    if UnicodeWidthStr::width(title) >= 72 {
                        long_titles += 1;
                    }
                }
            }
            for (index, left) in fixture.catalog.sessions.iter().enumerate() {
                for right in fixture.catalog.sessions.iter().skip(index + 1) {
                    if left.harness_id != right.harness_id
                        && left.display_name() == right.display_name()
                    {
                        repeated_across_sources = true;
                    }
                }
            }
            let seed = fixture.pty_seed();
            assert_eq!(seed.scenario, spec.id);
            assert!(!seed.observations.is_empty());
            assert!(!seed.prompts.is_empty());
            assert_eq!(seed.catalog.sessions, fixture.catalog.sessions);
            for observation in &seed.observations {
                assert!(observation.observed_at_unix_ns <= now);
                assert!(observation.revision == 0);
                assert!(
                    !PRIVATE_PROMPT_SENTINELS
                        .iter()
                        .any(|sentinel| observation.event_id.contains(sentinel))
                );
            }
            // Same explicit clock sample produces identical fixtures and seeds.
            let rebuilt = spec.build(now);
            assert_eq!(fixture.catalog.sessions, rebuilt.catalog.sessions);
            assert_eq!(fixture.catalog.notice, rebuilt.catalog.notice);
            assert_eq!(fixture.catalog.local_day, rebuilt.catalog.local_day);
            assert_eq!(fixture.observations, rebuilt.observations);
            assert_eq!(fixture.prompts, rebuilt.prompts);
            assert_eq!(fixture.expected, rebuilt.expected);
            assert_eq!(seed.observations, rebuilt.pty_seed().observations);
        }
        assert!(unicode_titles >= 3, "scenarios need Unicode titles");
        assert!(long_titles >= 1, "scenarios need a long title");
        assert!(
            repeated_across_sources,
            "a name must repeat across sources without merging identity"
        );
    }

    #[test]
    fn v2_g01_day_bounds_near_midnight() {
        assert_eq!(synthetic_day_bounds(0), 0..DAY_NS);
        let anchor = 1_700_000_000 * SECOND_NS;
        let midnight = anchor / DAY_NS * DAY_NS;
        assert_eq!(
            synthetic_day_bounds(midnight.saturating_sub(1)).end,
            midnight
        );
        assert_eq!(synthetic_day_bounds(midnight).start, midnight);
        assert_eq!(synthetic_day_bounds(midnight + DAY_NS - 1).start, midnight);
        assert!(synthetic_day_bounds(midnight).contains(&midnight));
        assert!(!synthetic_day_bounds(midnight).contains(&(midnight + DAY_NS)));
        for spec in registry() {
            let before_midnight = spec.build(midnight.saturating_sub(1));
            let after_midnight = spec.build(midnight);
            assert_eq!(before_midnight.catalog.local_day.end, midnight);
            assert_eq!(after_midnight.catalog.local_day.start, midnight);
            assert!(before_midnight.catalog.local_day.contains(&(midnight - 1)));
            assert!(after_midnight.catalog.local_day.contains(&midnight));
            validate_fixture(&before_midnight)
                .unwrap_or_else(|error| panic!("{} before midnight: {error}", spec.id.label()));
            validate_fixture(&after_midnight)
                .unwrap_or_else(|error| panic!("{} after midnight: {error}", spec.id.label()));
        }
        let verified = registered_scenario(ScenarioId::VerifiedCompletion, midnight);
        let expected = &verified.expected[0];
        assert_positive_contract(&verified, expected, 160, 40);
        let sections = HomeSections::from_catalog(Some(&verified.catalog));
        assert!(
            sections
                .for_review
                .iter()
                .any(|row| matches!(row, HomeRow::Review { .. })),
            "midnight-built verified completion stays in For review: {:?}",
            sections.rows().collect::<Vec<_>>()
        );
    }

    #[test]
    fn v2_g01_negative_controls_reject_drift() {
        let now = test_now();
        let active = registered_scenario(ScenarioId::Active, now);
        validate_fixture(&active).expect("positive fixture control passes");

        let mut wrong_identity = active.clone();
        wrong_identity.expected[0].identity.session = "v2-g01-missing-session".into();
        assert!(validate_fixture(&wrong_identity).is_err());

        let mut missing_evidence = active.clone();
        missing_evidence.expected[0].evidence = vec![EvidenceExpectation {
            event_id: Some("v2-g01-missing-event"),
            summary: "Synthetic evidence that does not exist",
        }];
        assert!(validate_fixture(&missing_evidence).is_err());

        let evidence_index = active
            .observations
            .iter()
            .position(|observation| observation.event_id == "v2-g01-active-codex-activity")
            .expect("codex activity event");
        for mutate in [
            (|observation: &mut Observation| {
                observation.identity.session_id = Some("v2-g01-active-pi".into());
            }) as fn(&mut Observation),
            |observation: &mut Observation| {
                observation.identity.worker_id = Some("worker-wrong".into());
            },
            |observation: &mut Observation| {
                observation.identity.turn_id = Some("v2-g01-turn-wrong".into());
            },
            |observation: &mut Observation| {
                observation.harness_id = ExtensionId::parse("harness.pi").unwrap();
            },
        ] {
            let mut wrong_owner = active.clone();
            mutate(&mut wrong_owner.observations[evidence_index]);
            let error = validate_fixture(&wrong_owner).expect_err("ownership mismatch must fail");
            assert!(
                error.contains("not owned") || error.contains("does not belong"),
                "{error}"
            );
        }

        let mut missing_prompt = active.clone();
        missing_prompt.prompts.pop();
        assert!(validate_fixture(&missing_prompt).is_err());

        let mut duplicate_event = active.clone();
        let first = duplicate_event.observations[0].clone();
        duplicate_event.observations.push(first);
        assert!(validate_fixture(&duplicate_event).is_err());

        let mut contradiction = active.clone();
        contradiction.expected[0].forbidden_claims = &["Working"];
        assert!(validate_fixture(&contradiction).is_err());

        let mut oversized_title = active.clone();
        oversized_title.catalog.sessions[0].task_title =
            Some("x".repeat(MAX_TITLE_BYTES + 1).into());
        assert!(
            validate_fixture(&oversized_title)
                .unwrap_err()
                .contains("task_title")
        );

        let mut oversized_path = active.clone();
        oversized_path.catalog.sessions[0].project_path =
            Some(format!("/synthetic/v2-g01/{}", "x".repeat(MAX_PATH_BYTES)).into());
        assert!(
            validate_fixture(&oversized_path)
                .unwrap_err()
                .contains("project_path")
        );

        let mut oversized_prompt = active.clone();
        oversized_prompt.prompts[0].text = "x".repeat(MAX_PROMPT_BYTES + 1);
        assert!(
            validate_fixture(&oversized_prompt)
                .unwrap_err()
                .contains("prompt text")
        );

        let mut oversized_notice = active.clone();
        oversized_notice.catalog.notice = Some("n".repeat(257));
        assert!(validate_fixture(&oversized_notice).is_err());

        let mut crowded = active.clone();
        let template = active.observations[0].clone();
        for index in 0..=MAX_FIXTURE_OBSERVATIONS {
            let mut extra = template.clone();
            extra.event_id = format!("v2-g01-extra-{index:03}");
            crowded.observations.push(extra);
        }
        assert!(
            validate_fixture(&crowded)
                .unwrap_err()
                .contains("not bounded")
        );

        let mut too_many_sessions = active.clone();
        let mut next = 0;
        while too_many_sessions.catalog.sessions.len() <= MAX_FIXTURE_SESSIONS {
            let mut row = active.catalog.sessions[0].clone();
            row.session_id = format!("v2-g01-extra-session-{next}");
            let mut expected = active.expected[0].clone();
            expected.identity.session = row.session_id.clone();
            too_many_sessions.catalog.sessions.push(row);
            too_many_sessions.expected.push(expected);
            next += 1;
        }
        assert!(
            validate_fixture(&too_many_sessions)
                .unwrap_err()
                .contains("session count")
        );
    }
}
