//! Explicit, source-reported permission decisions.
//!
//! A decision is evidence of one event only. It does not establish that a
//! permission is still effective; revocation, expiry and inherited rules need
//! separate authoritative evidence.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionDecision {
    /// Stable native request identity when the source supplies one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub decision: PermissionDecisionKind,
    /// Capability and target are preserved as reported by the source.
    pub capability: String,
    pub target: String,
    pub scope: PermissionScope,
    pub origin: PermissionOrigin,
}

impl PermissionDecision {
    pub fn is_valid(&self, worker_id: Option<&str>) -> bool {
        self.request_id.as_deref().is_none_or(valid_sha256)
            && valid_text(&self.capability, 128)
            && valid_text(&self.target, 2048)
            && (self.scope != PermissionScope::Worker || worker_id.is_some())
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecisionKind {
    Allowed,
    Denied,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionScope {
    Once,
    Session,
    Worker,
    Project,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionOrigin {
    User,
    Automatic,
    Rule,
    Unknown,
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn valid_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision(scope: PermissionScope) -> PermissionDecision {
        PermissionDecision {
            request_id: Some("a".repeat(64)),
            decision: PermissionDecisionKind::Allowed,
            capability: "write_files".into(),
            target: "./generated/".into(),
            scope,
            origin: PermissionOrigin::User,
        }
    }

    #[test]
    fn worker_scope_requires_an_observed_worker_identity() {
        assert!(decision(PermissionScope::Worker).is_valid(Some("worker-a")));
        assert!(!decision(PermissionScope::Worker).is_valid(None));
        assert!(decision(PermissionScope::Session).is_valid(None));
    }

    #[test]
    fn payload_rejects_unknown_fields_and_malformed_decisions() {
        let json = serde_json::to_string(&decision(PermissionScope::Once)).unwrap();
        assert!(
            serde_json::from_str::<PermissionDecision>(&json)
                .unwrap()
                .is_valid(None)
        );
        assert!(
            serde_json::from_str::<PermissionDecision>(
                &json.replace("\"decision\":\"allowed\"", "\"decision\":\"succeeded\"")
            )
            .is_err()
        );
        let mut invalid = decision(PermissionScope::Once);
        invalid.target = "\n".into();
        assert!(!invalid.is_valid(None));
    }
}
