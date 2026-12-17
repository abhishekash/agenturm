//! Shared pure provider-neutral turn lifecycle reducer.
//!
//! This module is intentionally independent from provider parsers and UI
//! projection. It reduces admitted observations into confirmed turn
//! lifecycles keyed by exact source, session, worker and turn identity.
//! Repeated `running` signals collapse into one initial start (only when the
//! complete page proves it is the initial signal) and repeated running updates;
//! explicit pause/resume, failure, interruption, completion and new-turn
//! transitions remain distinct. Newest visible revision per source event
//! identity wins before any grouping or ordering.

#![allow(dead_code)] // Wired into later V2 UI/persistence adapters.

use std::collections::BTreeMap;

use agenturm_kernel::work_summary::{FactRef, OutcomeState};
use agenturm_kernel::{
    ExtensionId, Observation, ObservationKind, ReadSnapshot, is_lifecycle_state,
};

/// Exact confirmed turn scope. A workerless turn has `worker_id = None`, which
/// stays distinct from any named worker.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(crate) struct TurnKey {
    pub(crate) source_id: ExtensionId,
    pub(crate) session_id: String,
    pub(crate) worker_id: Option<String>,
    pub(crate) turn_id: String,
}

impl TurnKey {
    /// Return the exact confirmed turn key for a row, or `None` when the row
    /// lacks an exact session or a non-empty turn identity.
    pub(crate) fn from_observation(row: &Observation) -> Option<Self> {
        let session_id = row
            .identity
            .session_id
            .as_deref()
            .filter(|id| !id.is_empty())?;
        let turn_id = row
            .identity
            .turn_id
            .as_deref()
            .filter(|id| !id.is_empty())?;
        Some(Self {
            source_id: row.harness_id.clone(),
            session_id: session_id.to_owned(),
            worker_id: row.identity.worker_id.clone(),
            turn_id: turn_id.to_owned(),
        })
    }
}

/// One explicit lifecycle transition preserved by the reducer. Repeated
/// running updates are collapsed and never emitted as extra starts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TurnTransitionKind {
    Started,
    Resumed,
    Paused,
    Completed,
    Failed,
    Interrupted,
}

impl TurnTransitionKind {
    pub(crate) fn is_terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Interrupted)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TurnTransition {
    pub(crate) kind: TurnTransitionKind,
    pub(crate) fact: FactRef,
    pub(crate) reason_code: Option<String>,
}

/// Latest recorded lifecycle state for the confirmed turn. This includes a
/// progress-only `running` signal even on an incomplete page; the absence of a
/// `Started` transition is what says the initial start was not confirmed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TurnOutcome {
    pub(crate) state: OutcomeState,
    pub(crate) recorded_state: String,
    pub(crate) reason_code: Option<String>,
    pub(crate) fact: FactRef,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct TurnLifecycle {
    pub(crate) key: TurnKey,
    pub(crate) transitions: Vec<TurnTransition>,
    pub(crate) outcome: TurnOutcome,
    pub(crate) signal_count: u64,
    pub(crate) collapsed_running_updates: u64,
    pub(crate) first_observed_at_unix_ns: u64,
    pub(crate) last_observed_at_unix_ns: u64,
}

impl TurnLifecycle {
    pub(crate) fn started(&self) -> Option<&TurnTransition> {
        self.transitions
            .iter()
            .find(|transition| transition.kind == TurnTransitionKind::Started)
    }
}

/// Reduce admitted observations into confirmed turn lifecycles.
///
/// `page_truncated` means earlier observations were omitted from the visible
/// page. On such a page the first visible `running` signal only proves
/// progress and never invents a start.
pub(crate) fn reduce_turn_lifecycles(
    evidence: &[&Observation],
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
) -> Vec<TurnLifecycle> {
    // Apply the newest visible revision per source-scoped event identity
    // before filtering, grouping or ordering. A correction therefore cannot
    // resurrect a superseded outcome or turn identity.
    let mut latest: BTreeMap<(&str, &str), &Observation> = BTreeMap::new();
    for &row in evidence {
        let current = latest
            .entry((row.harness_id.as_str(), row.event_id.as_str()))
            .or_insert(row);
        if row.revision > current.revision {
            *current = row;
        }
    }

    let mut rows: Vec<&Observation> = latest
        .into_values()
        .filter(|row| {
            let row = *row;
            matches!(
                &row.kind,
                ObservationKind::Lifecycle { state, .. } if is_lifecycle_state(state)
            ) && TurnKey::from_observation(row).is_some()
        })
        .collect();
    rows.sort_unstable_by_key(|row| observation_order(row));

    let mut groups: BTreeMap<TurnKey, Vec<&Observation>> = BTreeMap::new();
    for row in rows {
        let Some(key) = TurnKey::from_observation(row) else {
            continue;
        };
        groups.entry(key).or_default().push(row);
    }

    let mut turns: Vec<TurnLifecycle> = groups
        .into_iter()
        .map(|(key, rows)| reduce_confirmed_turn(key, rows, snapshot_id, page_truncated))
        .collect();
    turns.sort_by(|left, right| {
        (left.first_observed_at_unix_ns, &left.key)
            .cmp(&(right.first_observed_at_unix_ns, &right.key))
    });
    turns
}

fn observation_order(row: &Observation) -> (u64, &str, &str, u32) {
    (
        row.observed_at_unix_ns,
        row.harness_id.as_str(),
        row.event_id.as_str(),
        row.revision,
    )
}

fn reduce_confirmed_turn(
    key: TurnKey,
    rows: Vec<&Observation>,
    snapshot_id: Option<ReadSnapshot>,
    page_truncated: bool,
) -> TurnLifecycle {
    let mut transitions = Vec::new();
    let mut outcome: Option<TurnOutcome> = None;
    let mut signal_count = 0_u64;
    let mut collapsed_running_updates = 0_u64;
    let mut last_state: Option<&'static str> = None;
    let first_observed_at_unix_ns = rows.first().map_or(0, |row| row.observed_at_unix_ns);
    let last_observed_at_unix_ns = rows.last().map_or(0, |row| row.observed_at_unix_ns);

    for row in rows {
        let ObservationKind::Lifecycle { state, reason_code } = &row.kind else {
            continue;
        };
        if !is_lifecycle_state(state) {
            continue;
        }
        signal_count += 1;
        let fact = FactRef::from_observation(row, snapshot_id);
        outcome = Some(TurnOutcome {
            state: OutcomeState::from_recorded_state(state),
            recorded_state: state.clone(),
            reason_code: reason_code.clone(),
            fact: fact.clone(),
        });
        let state_key = match state.as_str() {
            "running" => "running",
            "paused" => "paused",
            "completed" => "completed",
            "failed" => "failed",
            "interrupted" => "interrupted",
            _ => continue,
        };
        let transition_kind = match state_key {
            "running" => match last_state {
                // Only a complete visible page proves the first running signal
                // is the initial start. A truncated page may have omitted the
                // real start, so a running signal there only proves progress.
                None if !page_truncated => Some(TurnTransitionKind::Started),
                None => None,
                Some("running") => {
                    collapsed_running_updates += 1;
                    None
                }
                // Explicit running after pause/failure/interruption/completion
                // is a preserved transition, never a fabricated new start.
                Some(_) => Some(TurnTransitionKind::Resumed),
            },
            "paused" => Some(TurnTransitionKind::Paused),
            "completed" => Some(TurnTransitionKind::Completed),
            "failed" => Some(TurnTransitionKind::Failed),
            "interrupted" => Some(TurnTransitionKind::Interrupted),
            _ => None,
        };
        if let Some(kind) = transition_kind {
            transitions.push(TurnTransition {
                kind,
                fact,
                reason_code: reason_code.clone(),
            });
        }
        last_state = Some(state_key);
    }

    TurnLifecycle {
        key,
        transitions,
        outcome: outcome.expect("confirmed turn contains an admitted lifecycle row"),
        signal_count,
        collapsed_running_updates,
        first_observed_at_unix_ns,
        last_observed_at_unix_ns,
    }
}

#[cfg(test)]
mod v2_e02_tests;
