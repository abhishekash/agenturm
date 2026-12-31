//! Stable Storage V2 observation kind and lifecycle state codes.
//!
//! The integer tables are versioned ([`OBSERVATION_CODE_VERSION`]) and
//! assigned explicitly by canonical wire name, independent of Rust enum
//! declaration order. A zero code is reserved and never identifies an admitted
//! kind or lifecycle state; unknown future values produce explicit
//! [`KindCodeError::UnsupportedKindCode`] or
//! [`KindCodeError::UnsupportedStateCode`] errors instead of falling back to
//! activity, success or a default state.
//!
//! The module is self-contained so the orchestrator can register it as
//! `pub mod v2_kind;` without changing its public contract. Every legacy
//! payload field and optional value is retained verbatim in
//! [`EncodedObservationKind::payload_json`]; encoding or decoding validates the
//! payload shape and its consistency with the stable kind and lifecycle state
//! codes.
//!
//! Hot-query rows can store [`HotQueryMetadata::kind_code`] and
//! [`HotQueryMetadata::state_code`] directly. `state_code` is `None` (SQL
//! `NULL`) if and only if the kind is not `lifecycle`; lifecycle rows always
//! have an admitted non-zero state code. Queries therefore never need JSON
//! extraction for these fields, and absence is distinct from any admitted
//! state code.

use agenturm_kernel::ObservationKind;
use serde_json::Value;
use std::fmt::{self, Display, Formatter};

/// Version of the stable integer discriminator code tables.
pub const OBSERVATION_CODE_VERSION: i64 = 1;

/// Reserved code that never identifies an admitted observation kind.
pub const KIND_CODE_UNKNOWN: i64 = 0;

pub const KIND_CODE_ACTIVITY: i64 = 1;
pub const KIND_CODE_CHECK: i64 = 2;
pub const KIND_CODE_CREDIT_USAGE: i64 = 3;
pub const KIND_CODE_DIAGNOSTIC: i64 = 4;
pub const KIND_CODE_FILE_CHANGE: i64 = 5;
pub const KIND_CODE_FILE_EDIT: i64 = 6;
pub const KIND_CODE_HOST_SAMPLE: i64 = 7;
pub const KIND_CODE_INTERNAL_REVIEW: i64 = 8;
pub const KIND_CODE_LIFECYCLE: i64 = 9;
pub const KIND_CODE_MCP_CALL: i64 = 10;
pub const KIND_CODE_MESSAGE: i64 = 11;
pub const KIND_CODE_METRIC_DESCRIPTOR: i64 = 12;
pub const KIND_CODE_METRIC_POINT: i64 = 13;
pub const KIND_CODE_NATIVE_REQUEST: i64 = 14;
pub const KIND_CODE_OTLP_ACTIVITY_LOG: i64 = 15;
pub const KIND_CODE_OTLP_ERROR_LOG: i64 = 16;
pub const KIND_CODE_PERMISSION_DECISION: i64 = 17;
pub const KIND_CODE_PULL_REQUEST_RAISED: i64 = 18;
pub const KIND_CODE_RELATIONSHIP: i64 = 19;
pub const KIND_CODE_REPORTED_COST: i64 = 20;
pub const KIND_CODE_SESSION_ENDED: i64 = 21;
pub const KIND_CODE_SESSION_STARTED: i64 = 22;
pub const KIND_CODE_SPAN_TOKEN_USAGE: i64 = 23;
pub const KIND_CODE_TOOL: i64 = 24;
pub const KIND_CODE_TRACE_PROGRESS: i64 = 25;
pub const KIND_CODE_TRACE_SPAN: i64 = 26;
pub const KIND_CODE_TRACE_SPAN_SUMMARY: i64 = 27;
pub const KIND_CODE_USAGE: i64 = 28;
pub const KIND_CODE_WORKER_LAUNCH: i64 = 29;
pub const KIND_CODE_WORKER_SPAWN: i64 = 30;
pub const KIND_CODE_ARTIFACT_REVISION: i64 = 31;

pub const KIND_CODES: [i64; 31] = [
    KIND_CODE_ACTIVITY,
    KIND_CODE_CHECK,
    KIND_CODE_CREDIT_USAGE,
    KIND_CODE_DIAGNOSTIC,
    KIND_CODE_FILE_CHANGE,
    KIND_CODE_FILE_EDIT,
    KIND_CODE_HOST_SAMPLE,
    KIND_CODE_INTERNAL_REVIEW,
    KIND_CODE_LIFECYCLE,
    KIND_CODE_MCP_CALL,
    KIND_CODE_MESSAGE,
    KIND_CODE_METRIC_DESCRIPTOR,
    KIND_CODE_METRIC_POINT,
    KIND_CODE_NATIVE_REQUEST,
    KIND_CODE_OTLP_ACTIVITY_LOG,
    KIND_CODE_OTLP_ERROR_LOG,
    KIND_CODE_PERMISSION_DECISION,
    KIND_CODE_PULL_REQUEST_RAISED,
    KIND_CODE_RELATIONSHIP,
    KIND_CODE_REPORTED_COST,
    KIND_CODE_SESSION_ENDED,
    KIND_CODE_SESSION_STARTED,
    KIND_CODE_SPAN_TOKEN_USAGE,
    KIND_CODE_TOOL,
    KIND_CODE_TRACE_PROGRESS,
    KIND_CODE_TRACE_SPAN,
    KIND_CODE_TRACE_SPAN_SUMMARY,
    KIND_CODE_USAGE,
    KIND_CODE_WORKER_LAUNCH,
    KIND_CODE_WORKER_SPAWN,
    KIND_CODE_ARTIFACT_REVISION,
];

/// Reserved code that never identifies an admitted lifecycle state.
pub const STATE_CODE_UNKNOWN: i64 = 0;

pub const STATE_CODE_RUNNING: i64 = 1;
pub const STATE_CODE_COMPLETED: i64 = 2;
pub const STATE_CODE_INTERRUPTED: i64 = 3;
pub const STATE_CODE_FAILED: i64 = 4;
pub const STATE_CODE_PAUSED: i64 = 5;

pub const LIFECYCLE_STATE_CODES: [i64; 5] = [
    STATE_CODE_RUNNING,
    STATE_CODE_COMPLETED,
    STATE_CODE_INTERRUPTED,
    STATE_CODE_FAILED,
    STATE_CODE_PAUSED,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KindCodeSpec {
    pub code: i64,
    pub name: &'static str,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StateCodeSpec {
    pub code: i64,
    pub name: &'static str,
}

/// Hot-query columns for one observation kind payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HotQueryMetadata {
    pub kind_code: i64,
    /// `None` iff the kind is not lifecycle; never a zero/default code.
    pub state_code: Option<i64>,
}

impl HotQueryMetadata {
    pub const fn is_lifecycle(&self) -> bool {
        self.kind_code == KIND_CODE_LIFECYCLE
    }

    pub const fn has_state_code(&self) -> bool {
        self.state_code.is_some()
    }
}

/// Legacy payload plus stable discriminator columns.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EncodedObservationKind {
    pub kind_code: i64,
    pub state_code: Option<i64>,
    pub payload_json: String,
}

impl EncodedObservationKind {
    pub fn hot_query_metadata(&self) -> HotQueryMetadata {
        HotQueryMetadata {
            kind_code: self.kind_code,
            state_code: self.state_code,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum KindCodeError {
    MalformedJson(String),
    InvalidPayload(String),
    Serialization(String),
    UnsupportedKindCode(i64),
    UnsupportedKindName(String),
    UnsupportedStateCode(i64),
    UnsupportedLifecycleState(String),
    KindCodeMismatch { code: i64, payload_kind: String },
    StateCodeMissing { kind_code: i64 },
    StateCodeUnexpected { kind_code: i64, state_code: i64 },
    StateCodeMismatch { code: i64, payload_state: String },
}

impl Display for KindCodeError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedJson(message) => {
                write!(formatter, "malformed observation kind JSON: {message}")
            }
            Self::InvalidPayload(message) => {
                write!(formatter, "invalid observation kind payload: {message}")
            }
            Self::Serialization(message) => {
                write!(
                    formatter,
                    "observation kind serialization failed: {message}"
                )
            }
            Self::UnsupportedKindCode(code) => {
                write!(formatter, "unsupported observation kind code: {code}")
            }
            Self::UnsupportedKindName(name) => {
                write!(formatter, "unsupported observation kind: {name}")
            }
            Self::UnsupportedStateCode(code) => {
                write!(formatter, "unsupported lifecycle state code: {code}")
            }
            Self::UnsupportedLifecycleState(state) => {
                write!(formatter, "unsupported lifecycle state: {state}")
            }
            Self::KindCodeMismatch { code, payload_kind } => write!(
                formatter,
                "observation kind code {code} does not match payload kind {payload_kind}"
            ),
            Self::StateCodeMissing { kind_code } => write!(
                formatter,
                "lifecycle kind code {kind_code} requires a state code"
            ),
            Self::StateCodeUnexpected {
                kind_code,
                state_code,
            } => write!(
                formatter,
                "non-lifecycle kind code {kind_code} must not carry state code {state_code}"
            ),
            Self::StateCodeMismatch {
                code,
                payload_state,
            } => write!(
                formatter,
                "lifecycle state code {code} does not match payload state {payload_state}"
            ),
        }
    }
}

impl std::error::Error for KindCodeError {}

struct ParsedPayload {
    kind: ObservationKind,
    kind_name: String,
    kind_code: i64,
    state_code: Option<i64>,
}

fn parse_payload(kind_json: &str) -> Result<ParsedPayload, KindCodeError> {
    let value: Value = serde_json::from_str(kind_json)
        .map_err(|error| KindCodeError::MalformedJson(error.to_string()))?;
    let object = value.as_object().ok_or_else(|| {
        KindCodeError::InvalidPayload("observation kind payload must be a JSON object".into())
    })?;
    let kind_name = object
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            KindCodeError::InvalidPayload(
                "observation kind payload must have a string kind field".into(),
            )
        })?
        .to_owned();
    let payload_kind_code = kind_code_for_name(&kind_name)?;
    // Deserialize the original text rather than the Value so duplicate fields
    // and every serde shape check are enforced exactly as for legacy rows.
    let kind: ObservationKind = serde_json::from_str(kind_json)
        .map_err(|error| KindCodeError::InvalidPayload(error.to_string()))?;
    let kind_code = self::kind_code(&kind)?;
    if kind_code != payload_kind_code {
        return Err(KindCodeError::KindCodeMismatch {
            code: kind_code,
            payload_kind: kind_name,
        });
    }
    let state_code = state_code(&kind)?;
    Ok(ParsedPayload {
        kind,
        kind_name,
        kind_code,
        state_code,
    })
}

/// Returns the stable integer code for a typed observation kind.
pub fn kind_code(kind: &ObservationKind) -> Result<i64, KindCodeError> {
    match kind {
        ObservationKind::SessionStarted => Ok(KIND_CODE_SESSION_STARTED),
        ObservationKind::SessionEnded => Ok(KIND_CODE_SESSION_ENDED),
        ObservationKind::Activity { .. } => Ok(KIND_CODE_ACTIVITY),
        ObservationKind::Tool { .. } => Ok(KIND_CODE_TOOL),
        ObservationKind::FileEdit(_) => Ok(KIND_CODE_FILE_EDIT),
        ObservationKind::FileChange(_) => Ok(KIND_CODE_FILE_CHANGE),
        ObservationKind::McpCall { .. } => Ok(KIND_CODE_MCP_CALL),
        ObservationKind::TraceSpan(_) => Ok(KIND_CODE_TRACE_SPAN),
        ObservationKind::TraceProgress(_) => Ok(KIND_CODE_TRACE_PROGRESS),
        ObservationKind::HostSample(_) => Ok(KIND_CODE_HOST_SAMPLE),
        ObservationKind::MetricPoint(_) => Ok(KIND_CODE_METRIC_POINT),
        ObservationKind::MetricDescriptor(_) => Ok(KIND_CODE_METRIC_DESCRIPTOR),
        ObservationKind::TraceSpanSummary(_) => Ok(KIND_CODE_TRACE_SPAN_SUMMARY),
        ObservationKind::OtlpActivityLog(_) => Ok(KIND_CODE_OTLP_ACTIVITY_LOG),
        ObservationKind::OtlpErrorLog(_) => Ok(KIND_CODE_OTLP_ERROR_LOG),
        ObservationKind::InternalReview(_) => Ok(KIND_CODE_INTERNAL_REVIEW),
        ObservationKind::NativeRequest(_) => Ok(KIND_CODE_NATIVE_REQUEST),
        ObservationKind::PermissionDecision(_) => Ok(KIND_CODE_PERMISSION_DECISION),
        ObservationKind::Lifecycle { state, .. } => {
            lifecycle_state_code(state)?;
            Ok(KIND_CODE_LIFECYCLE)
        }
        ObservationKind::Check { .. } => Ok(KIND_CODE_CHECK),
        ObservationKind::PullRequestRaised { .. } => Ok(KIND_CODE_PULL_REQUEST_RAISED),
        ObservationKind::Relationship { .. } => Ok(KIND_CODE_RELATIONSHIP),
        ObservationKind::WorkerSpawn(_) => Ok(KIND_CODE_WORKER_SPAWN),
        ObservationKind::WorkerLaunch(_) => Ok(KIND_CODE_WORKER_LAUNCH),
        ObservationKind::Message { .. } => Ok(KIND_CODE_MESSAGE),
        ObservationKind::Diagnostic { .. } => Ok(KIND_CODE_DIAGNOSTIC),
        ObservationKind::Usage { .. } => Ok(KIND_CODE_USAGE),
        ObservationKind::CreditUsage { .. } => Ok(KIND_CODE_CREDIT_USAGE),
        ObservationKind::ReportedCost(_) => Ok(KIND_CODE_REPORTED_COST),
        ObservationKind::SpanTokenUsage(_) => Ok(KIND_CODE_SPAN_TOKEN_USAGE),
        ObservationKind::ArtifactRevision(_) => Ok(KIND_CODE_ARTIFACT_REVISION),
    }
}

/// Returns the stable lifecycle state code, or `None` for every non-lifecycle
/// kind. Absence is represented only as `None`, never as reserved code zero.
pub fn state_code(kind: &ObservationKind) -> Result<Option<i64>, KindCodeError> {
    match kind {
        ObservationKind::Lifecycle { state, .. } => lifecycle_state_code(state).map(Some),
        _ => Ok(None),
    }
}

/// Extracts the hot-query kind and state codes without JSON extraction.
pub fn hot_query_metadata(kind: &ObservationKind) -> Result<HotQueryMetadata, KindCodeError> {
    Ok(HotQueryMetadata {
        kind_code: kind_code(kind)?,
        state_code: state_code(kind)?,
    })
}

/// Validates a legacy kind JSON payload and extracts its hot-query columns.
pub fn hot_query_metadata_from_json(kind_json: &str) -> Result<HotQueryMetadata, KindCodeError> {
    Ok(encode_kind_json(kind_json)?.hot_query_metadata())
}

/// Encodes a typed kind into stable codes and a lossless legacy JSON payload.
pub fn encode_kind(kind: &ObservationKind) -> Result<EncodedObservationKind, KindCodeError> {
    let kind_code = kind_code(kind)?;
    let state_code = state_code(kind)?;
    let payload_json = serde_json::to_string(kind)
        .map_err(|error| KindCodeError::Serialization(error.to_string()))?;
    Ok(EncodedObservationKind {
        kind_code,
        state_code,
        payload_json,
    })
}

/// Validates legacy kind JSON and preserves its bytes as the stored payload.
pub fn encode_kind_json(kind_json: &str) -> Result<EncodedObservationKind, KindCodeError> {
    let parsed = parse_payload(kind_json)?;
    Ok(EncodedObservationKind {
        kind_code: parsed.kind_code,
        state_code: parsed.state_code,
        payload_json: kind_json.to_owned(),
    })
}

/// Decodes an encoded kind back to the original typed observation kind.
pub fn decode_kind(encoded: &EncodedObservationKind) -> Result<ObservationKind, KindCodeError> {
    decode_kind_fields(encoded.kind_code, encoded.state_code, &encoded.payload_json)
}

/// Decodes stable kind/state codes and a legacy payload after validating that
/// the codes, payload shape, variant and lifecycle state agree.
pub fn decode_kind_fields(
    kind_code: i64,
    state_code: Option<i64>,
    payload_json: &str,
) -> Result<ObservationKind, KindCodeError> {
    let _ = kind_spec(kind_code)?;
    let parsed = parse_payload(payload_json)?;
    if parsed.kind_code != kind_code {
        return Err(KindCodeError::KindCodeMismatch {
            code: kind_code,
            payload_kind: parsed.kind_name,
        });
    }
    match &parsed.kind {
        ObservationKind::Lifecycle { state, .. } => {
            let expected_state_code = lifecycle_state_code(state)?;
            let Some(provided_state_code) = state_code else {
                return Err(KindCodeError::StateCodeMissing { kind_code });
            };
            let _ = state_spec(provided_state_code)?;
            if provided_state_code != expected_state_code {
                return Err(KindCodeError::StateCodeMismatch {
                    code: provided_state_code,
                    payload_state: state.clone(),
                });
            }
        }
        _ => {
            if let Some(provided_state_code) = state_code {
                let _ = state_spec(provided_state_code)?;
                return Err(KindCodeError::StateCodeUnexpected {
                    kind_code,
                    state_code: provided_state_code,
                });
            }
        }
    }
    Ok(parsed.kind)
}

/// Resolves an admitted kind code to its canonical wire name; unknown future
/// and reserved codes return [`KindCodeError::UnsupportedKindCode`].
pub fn kind_spec(code: i64) -> Result<KindCodeSpec, KindCodeError> {
    let name = match code {
        KIND_CODE_ACTIVITY => "activity",
        KIND_CODE_CHECK => "check",
        KIND_CODE_CREDIT_USAGE => "credit_usage",
        KIND_CODE_DIAGNOSTIC => "diagnostic",
        KIND_CODE_FILE_CHANGE => "file_change",
        KIND_CODE_FILE_EDIT => "file_edit",
        KIND_CODE_HOST_SAMPLE => "host_sample",
        KIND_CODE_INTERNAL_REVIEW => "internal_review",
        KIND_CODE_LIFECYCLE => "lifecycle",
        KIND_CODE_MCP_CALL => "mcp_call",
        KIND_CODE_MESSAGE => "message",
        KIND_CODE_METRIC_DESCRIPTOR => "metric_descriptor",
        KIND_CODE_METRIC_POINT => "metric_point",
        KIND_CODE_NATIVE_REQUEST => "native_request",
        KIND_CODE_OTLP_ACTIVITY_LOG => "otlp_activity_log",
        KIND_CODE_OTLP_ERROR_LOG => "otlp_error_log",
        KIND_CODE_PERMISSION_DECISION => "permission_decision",
        KIND_CODE_PULL_REQUEST_RAISED => "pull_request_raised",
        KIND_CODE_RELATIONSHIP => "relationship",
        KIND_CODE_REPORTED_COST => "reported_cost",
        KIND_CODE_SESSION_ENDED => "session_ended",
        KIND_CODE_SESSION_STARTED => "session_started",
        KIND_CODE_SPAN_TOKEN_USAGE => "span_token_usage",
        KIND_CODE_TOOL => "tool",
        KIND_CODE_TRACE_PROGRESS => "trace_progress",
        KIND_CODE_TRACE_SPAN => "trace_span",
        KIND_CODE_TRACE_SPAN_SUMMARY => "trace_span_summary",
        KIND_CODE_USAGE => "usage",
        KIND_CODE_WORKER_LAUNCH => "worker_launch",
        KIND_CODE_WORKER_SPAWN => "worker_spawn",
        KIND_CODE_ARTIFACT_REVISION => "artifact_revision",
        _ => return Err(KindCodeError::UnsupportedKindCode(code)),
    };
    Ok(KindCodeSpec { code, name })
}

/// Resolves an admitted lifecycle state code to its canonical wire name.
pub fn state_spec(code: i64) -> Result<StateCodeSpec, KindCodeError> {
    let name = match code {
        STATE_CODE_RUNNING => "running",
        STATE_CODE_COMPLETED => "completed",
        STATE_CODE_INTERRUPTED => "interrupted",
        STATE_CODE_FAILED => "failed",
        STATE_CODE_PAUSED => "paused",
        _ => return Err(KindCodeError::UnsupportedStateCode(code)),
    };
    Ok(StateCodeSpec { code, name })
}

/// Maps a canonical legacy kind name to its stable numeric code.
pub fn kind_code_for_name(name: &str) -> Result<i64, KindCodeError> {
    let code = match name {
        "activity" => KIND_CODE_ACTIVITY,
        "check" => KIND_CODE_CHECK,
        "credit_usage" => KIND_CODE_CREDIT_USAGE,
        "diagnostic" => KIND_CODE_DIAGNOSTIC,
        "file_change" => KIND_CODE_FILE_CHANGE,
        "file_edit" => KIND_CODE_FILE_EDIT,
        "host_sample" => KIND_CODE_HOST_SAMPLE,
        "internal_review" => KIND_CODE_INTERNAL_REVIEW,
        "lifecycle" => KIND_CODE_LIFECYCLE,
        "mcp_call" => KIND_CODE_MCP_CALL,
        "message" => KIND_CODE_MESSAGE,
        "metric_descriptor" => KIND_CODE_METRIC_DESCRIPTOR,
        "metric_point" => KIND_CODE_METRIC_POINT,
        "native_request" => KIND_CODE_NATIVE_REQUEST,
        "otlp_activity_log" => KIND_CODE_OTLP_ACTIVITY_LOG,
        "otlp_error_log" => KIND_CODE_OTLP_ERROR_LOG,
        "permission_decision" => KIND_CODE_PERMISSION_DECISION,
        "pull_request_raised" => KIND_CODE_PULL_REQUEST_RAISED,
        "relationship" => KIND_CODE_RELATIONSHIP,
        "reported_cost" => KIND_CODE_REPORTED_COST,
        "session_ended" => KIND_CODE_SESSION_ENDED,
        "session_started" => KIND_CODE_SESSION_STARTED,
        "span_token_usage" => KIND_CODE_SPAN_TOKEN_USAGE,
        "tool" => KIND_CODE_TOOL,
        "trace_progress" => KIND_CODE_TRACE_PROGRESS,
        "trace_span" => KIND_CODE_TRACE_SPAN,
        "trace_span_summary" => KIND_CODE_TRACE_SPAN_SUMMARY,
        "usage" => KIND_CODE_USAGE,
        "worker_launch" => KIND_CODE_WORKER_LAUNCH,
        "worker_spawn" => KIND_CODE_WORKER_SPAWN,
        "artifact_revision" => KIND_CODE_ARTIFACT_REVISION,
        _ => return Err(KindCodeError::UnsupportedKindName(name.to_owned())),
    };
    Ok(code)
}

/// Maps an admitted lifecycle state name to its stable numeric code.
pub fn lifecycle_state_code(state: &str) -> Result<i64, KindCodeError> {
    let code = match state {
        "running" => STATE_CODE_RUNNING,
        "completed" => STATE_CODE_COMPLETED,
        "interrupted" => STATE_CODE_INTERRUPTED,
        "failed" => STATE_CODE_FAILED,
        "paused" => STATE_CODE_PAUSED,
        _ => {
            return Err(KindCodeError::UnsupportedLifecycleState(state.to_owned()));
        }
    };
    Ok(code)
}

/// Maps an admitted lifecycle state code to its canonical wire name.
pub fn lifecycle_state_name(code: i64) -> Result<&'static str, KindCodeError> {
    state_spec(code).map(|spec| spec.name)
}
