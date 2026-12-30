#![allow(dead_code)]
//! Narrowly owned typed route state and bounded target verification for native
//! return.
//!
//! The types here are provider-neutral and contain only bounded terminal
//! identity (pane id, pid, process start) and request identity. They never
//! carry prompt text, command lines, file paths or tool payloads, and they
//! never execute a resume command, select a tmux pane, or approve a request.
//! Callers remain responsible for performing an explicit operator action.

use agenturm_ui::{RequestActions, RequestEntry, ResumeRuntime, WorkAnchor};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) const WORKER_MESSAGE: &str =
    "This request belongs to a worker. Its native terminal could not be verified.";
pub(crate) const NO_UNIQUE_SOURCE_MESSAGE: &str =
    "No unique configured native source was verified for this request";
pub(crate) const SAFE_COPY_MESSAGE: &str = "No unique live tmux pane was verified. A safe resume command is available to copy only; Agenturm never runs it.";
pub(crate) const AMBIGUOUS_MESSAGE: &str = "Multiple live terminal targets matched this request (ambiguous). No terminal was selected or guessed.";
pub(crate) const STALE_MESSAGE: &str = "The verified terminal target or request evidence changed before handoff. Refresh and check the request again.";
pub(crate) const UNAVAILABLE_PLATFORM_MESSAGE: &str = "Live terminal routing is unavailable on this platform. Open this session in its native terminal.";
pub(crate) const NO_SAFE_RESUME_MESSAGE: &str = "No unique live tmux pane was verified and no safe resume-copy fallback is available for this provider; the terminal handoff is unavailable. Open this session in its native terminal.";

const MAX_CANDIDATES: usize = 4096;

/// Why live terminal probing is unavailable on this host or transport.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PlatformLimitation {
    UnsupportedOs,
    NoTmux,
    TmuxProbeFailed,
    RemoteRouteUnavailable,
}

impl PlatformLimitation {
    fn message(self) -> &'static str {
        match self {
            Self::UnsupportedOs => UNAVAILABLE_PLATFORM_MESSAGE,
            Self::NoTmux => {
                "Live terminal routing is unavailable because tmux is not present on this host. Open this session in its native terminal."
            }
            Self::TmuxProbeFailed => {
                "Live terminal routing is unavailable because the tmux state on this host could not be verified. Open this session in its native terminal. If the execution is on a receiver host, configure an authenticated host route with --route-file <path> --save-route and reopen the cockpit."
            }
            Self::RemoteRouteUnavailable => {
                "The configured host route is unavailable: it did not answer with the expected bounded output. Verify the route command and its authentication; this cockpit never guesses or selects a remote pane."
            }
        }
    }
}

/// Why a source or session cannot present any native handoff action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SourceLimitation {
    NoUniqueSourceBinding,
    UnsupportedPlugin,
    InvalidSessionIdentifier,
    ResumeFallbackUnsupported,
}

impl SourceLimitation {
    fn message(self) -> &'static str {
        match self {
            Self::NoUniqueSourceBinding => NO_UNIQUE_SOURCE_MESSAGE,
            Self::UnsupportedPlugin | Self::InvalidSessionIdentifier => super::INVALID_RESUME,
            Self::ResumeFallbackUnsupported => NO_SAFE_RESUME_MESSAGE,
        }
    }
}

/// Why previously observed route or request evidence is no longer presentable.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum StaleReason {
    ReceiverIdentityChanged,
    HistoryReplaced,
    SnapshotMismatch,
    RequestChanged,
    TargetVanished,
    TargetReplaced,
}

impl StaleReason {
    fn message(self) -> &'static str {
        match self {
            Self::ReceiverIdentityChanged | Self::HistoryReplaced | Self::SnapshotMismatch => {
                STALE_MESSAGE
            }
            Self::RequestChanged => {
                "This exact request changed, is no longer pending, or its history is incomplete. Refresh Agents or Workflow."
            }
            Self::TargetVanished => {
                "The verified terminal target disappeared before the handoff was presented. No terminal was selected."
            }
            Self::TargetReplaced => {
                "The verified terminal target was replaced before the handoff was presented. No terminal was selected."
            }
        }
    }
}

/// Bounded opaque identity of one verified live tmux target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LiveTarget {
    pub pane: String,
    pub pane_pid: u32,
    pub process_pid: u32,
    pub process_start: u64,
}

impl LiveTarget {
    fn is_bounded(&self) -> bool {
        valid_pane_id(&self.pane)
            && self.pane_pid > 0
            && self.process_pid > 0
            && self.process_start > 0
    }
}

/// Typed outcome of native return classification. Each state is exclusive:
/// a verified live target is never offered together with a duplicate-prone
/// resume copy, an ambiguous target never guesses a pane, and stale evidence
/// never presents a handoff.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RouteState {
    VerifiedLiveTarget {
        target: LiveTarget,
    },
    SafeResumeCopyFallback {
        runtime: ResumeRuntime,
    },
    AmbiguousTarget {
        candidates: usize,
    },
    UnsupportedWorker,
    UnavailablePlatform {
        reason: PlatformLimitation,
        copy_fallback: Option<ResumeRuntime>,
    },
    StaleEvidence {
        reason: StaleReason,
    },
    UnsupportedSource {
        reason: SourceLimitation,
    },
}

impl RouteState {
    /// Operator-safe explanation for this exact state. Never includes private
    /// prompt, command, path or payload content.
    pub(crate) fn message(&self) -> &'static str {
        match self {
            Self::VerifiedLiveTarget { .. } => "Verified unique live tmux target.",
            Self::SafeResumeCopyFallback { .. } => SAFE_COPY_MESSAGE,
            Self::AmbiguousTarget { .. } => AMBIGUOUS_MESSAGE,
            Self::UnsupportedWorker => WORKER_MESSAGE,
            Self::UnavailablePlatform { reason, .. } => reason.message(),
            Self::StaleEvidence { reason } => reason.message(),
            Self::UnsupportedSource { reason } => reason.message(),
        }
    }

    /// Safe resume-copy fallback for this state, if any. A verified live
    /// target never returns one so a live session cannot be duplicated.
    pub(crate) fn copy_runtime(&self) -> Option<ResumeRuntime> {
        match self {
            Self::SafeResumeCopyFallback { runtime } => Some(*runtime),
            Self::UnavailablePlatform { copy_fallback, .. } => *copy_fallback,
            _ => None,
        }
    }

    pub(crate) fn verified_target(&self) -> Option<&LiveTarget> {
        match self {
            Self::VerifiedLiveTarget { target } => Some(target),
            _ => None,
        }
    }

    pub(crate) fn is_ambiguous(&self) -> bool {
        matches!(self, Self::AmbiguousTarget { .. })
    }

    pub(crate) fn is_stale(&self) -> bool {
        matches!(self, Self::StaleEvidence { .. })
    }

    /// Existing request-action surface derived strictly from this typed state.
    /// `locate` is true only for a unique verified live target. `copy_resume`
    /// is true only for an explicit safe fallback. No state offers both.
    pub(crate) fn actions(&self, launch_label: Option<&'static str>) -> RequestActions {
        let locate = matches!(self, Self::VerifiedLiveTarget { .. });
        let copy_resume = self.copy_runtime().is_some();
        let show_label = !locate
            && matches!(
                self,
                Self::SafeResumeCopyFallback { .. }
                    | Self::AmbiguousTarget { .. }
                    | Self::UnavailablePlatform { .. }
                    | Self::UnsupportedSource {
                        reason: SourceLimitation::ResumeFallbackUnsupported,
                    }
            );
        RequestActions {
            locate,
            copy_resume,
            launch_label: show_label
                .then(|| launch_label.map(str::to_owned))
                .flatten(),
        }
    }
}

/// Bounded process identity used by local terminal resolution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ProcessRecord {
    pub pid: u32,
    pub parent: u32,
    pub start: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct LocalPane {
    pub pane: String,
    pub pane_pid: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TmuxFailure {
    Missing,
    Failed,
}

impl TmuxFailure {
    pub(crate) fn limitation(self) -> PlatformLimitation {
        match self {
            Self::Missing => PlatformLimitation::NoTmux,
            Self::Failed => PlatformLimitation::TmuxProbeFailed,
        }
    }
}

/// Typed result of one bounded local terminal probe.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ProbeOutcome {
    Verified(LiveTarget),
    NoCandidate,
    Ambiguous { candidates: usize },
    Unavailable(PlatformLimitation),
    Stale(StaleReason),
}

pub(crate) fn valid_pane_id(pane: &str) -> bool {
    pane.strip_prefix('%').is_some_and(|digits| {
        !digits.is_empty() && digits.len() <= 16 && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

/// Combine a probe outcome with the source's resume-copy capability into one
/// typed route state. `copy_runtime` is `None` for providers without a safe
/// resume-copy fallback.
pub(crate) fn route_state_from_probe(
    outcome: ProbeOutcome,
    copy_runtime: Option<ResumeRuntime>,
) -> RouteState {
    match outcome {
        ProbeOutcome::Verified(target) if target.is_bounded() => {
            RouteState::VerifiedLiveTarget { target }
        }
        ProbeOutcome::Verified(_) => RouteState::StaleEvidence {
            reason: StaleReason::TargetReplaced,
        },
        ProbeOutcome::NoCandidate => match copy_runtime {
            Some(runtime) => RouteState::SafeResumeCopyFallback { runtime },
            None => RouteState::UnsupportedSource {
                reason: SourceLimitation::ResumeFallbackUnsupported,
            },
        },
        ProbeOutcome::Ambiguous { candidates } => RouteState::AmbiguousTarget {
            candidates: candidates.min(MAX_CANDIDATES),
        },
        ProbeOutcome::Unavailable(reason) => RouteState::UnavailablePlatform {
            reason,
            copy_fallback: copy_runtime,
        },
        ProbeOutcome::Stale(reason) => RouteState::StaleEvidence { reason },
    }
}

/// Resolve one unique local pane from the recorded process closure without
/// touching /proc or tmux. Multiple matching panes or multiple matching roots
/// in the same pane stay explicitly ambiguous.
pub(crate) fn resolve_local_target(
    roots: &BTreeSet<u32>,
    processes: &BTreeMap<u32, ProcessRecord>,
    panes: &[LocalPane],
) -> ProbeOutcome {
    if roots.is_empty() {
        return ProbeOutcome::NoCandidate;
    }
    let mut candidates = panes.iter().filter(|pane| {
        valid_pane_id(&pane.pane) && pane.pane_pid > 0 && processes.contains_key(&pane.pane_pid)
    });
    let Some(first) = candidates.next() else {
        return ProbeOutcome::NoCandidate;
    };
    let mut candidate_count = 1usize;
    for _ in candidates {
        candidate_count += 1;
        if candidate_count >= MAX_CANDIDATES {
            break;
        }
    }
    if candidate_count > 1 {
        return ProbeOutcome::Ambiguous {
            candidates: candidate_count,
        };
    }
    let mut verified = Vec::new();
    for &root in roots {
        let Some(record) = processes.get(&root).copied() else {
            continue;
        };
        if ancestry_reaches(processes, root, first.pane_pid) {
            verified.push(record);
        }
    }
    match verified.as_slice() {
        [] => ProbeOutcome::NoCandidate,
        [root] => ProbeOutcome::Verified(LiveTarget {
            pane: first.pane.clone(),
            pane_pid: first.pane_pid,
            process_pid: root.pid,
            process_start: root.start,
        }),
        many => ProbeOutcome::Ambiguous {
            candidates: many.len(),
        },
    }
}

fn ancestry_reaches(processes: &BTreeMap<u32, ProcessRecord>, root: u32, pane_pid: u32) -> bool {
    let mut current = root;
    for _ in 0..64 {
        if current == pane_pid {
            return true;
        }
        let Some(record) = processes.get(&current) else {
            return false;
        };
        if record.parent <= 1 || record.parent == current {
            return false;
        }
        current = record.parent;
    }
    false
}

/// Recheck a previously resolved local target against fresh observations taken
/// immediately before presenting or focusing the handoff.
pub(crate) fn verify_local_target(
    target: &LiveTarget,
    root_cmdline_matches: bool,
    current_root: Option<ProcessRecord>,
    current_pane_pid: Option<u32>,
) -> Result<(), StaleReason> {
    let Some(current_root) = current_root else {
        return Err(StaleReason::TargetVanished);
    };
    if current_root.pid != target.process_pid || current_root.start != target.process_start {
        return Err(StaleReason::TargetReplaced);
    }
    if !root_cmdline_matches {
        return Err(StaleReason::TargetReplaced);
    }
    match current_pane_pid {
        None => Err(StaleReason::TargetVanished),
        Some(pid) if pid != target.pane_pid => Err(StaleReason::TargetReplaced),
        Some(_) => Ok(()),
    }
}

/// Exact identity of the request and receiver a handoff was prepared for.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HandoffIdentity {
    receiver_identity: Option<String>,
    owner: WorkAnchor,
    event_id: String,
    revision: u32,
    timestamp: u64,
    reason: String,
    history_identity: Option<String>,
    snapshot_id: agenturm_kernel::ReadSnapshot,
}

impl HandoffIdentity {
    pub(crate) fn of(receiver_identity: Option<&str>, request: &RequestEntry) -> Self {
        Self {
            receiver_identity: receiver_identity.map(str::to_owned),
            owner: request.owner.clone(),
            event_id: request.event_id.clone(),
            revision: request.revision,
            timestamp: request.timestamp,
            reason: request.reason.clone(),
            history_identity: request.proof.history_identity.clone(),
            snapshot_id: request.proof.snapshot_id,
        }
    }

    /// Exact recheck of receiver, source, session, worker, turn, request
    /// occurrence and source snapshot. Any change stays stale evidence.
    pub(crate) fn recheck(
        &self,
        receiver_identity: Option<&str>,
        request: &RequestEntry,
    ) -> Result<(), StaleReason> {
        if self.receiver_identity.as_deref() != receiver_identity {
            return Err(StaleReason::ReceiverIdentityChanged);
        }
        if self.history_identity != request.proof.history_identity {
            return Err(StaleReason::HistoryReplaced);
        }
        if self.snapshot_id != request.proof.snapshot_id {
            return Err(StaleReason::SnapshotMismatch);
        }
        if self.owner != request.owner
            || self.event_id != request.event_id
            || self.revision != request.revision
            || self.timestamp != request.timestamp
            || self.reason != request.reason
        {
            return Err(StaleReason::RequestChanged);
        }
        Ok(())
    }
}

/// A route state captured for presentation, rechecked against the exact
/// current request, receiver and freshly probed target immediately before the
/// handoff is shown or focused.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PendingHandoff {
    identity: HandoffIdentity,
    state: RouteState,
}

impl PendingHandoff {
    pub(crate) fn capture(
        receiver_identity: Option<&str>,
        request: &RequestEntry,
        state: RouteState,
    ) -> Self {
        Self {
            identity: HandoffIdentity::of(receiver_identity, request),
            state,
        }
    }

    pub(crate) fn state(&self) -> &RouteState {
        &self.state
    }

    /// Recheck request/receiver identity and current target. A verified target
    /// that changed identity becomes stale evidence rather than a new target.
    pub(crate) fn confirm(
        &self,
        receiver_identity: Option<&str>,
        current_request: &RequestEntry,
        current_state: RouteState,
    ) -> RouteState {
        if let Err(reason) = self.identity.recheck(receiver_identity, current_request) {
            return RouteState::StaleEvidence { reason };
        }
        match (&self.state, &current_state) {
            (
                RouteState::VerifiedLiveTarget { target: expected },
                RouteState::VerifiedLiveTarget { target: current },
            ) if expected != current => RouteState::StaleEvidence {
                reason: StaleReason::TargetReplaced,
            },
            (RouteState::VerifiedLiveTarget { .. }, RouteState::VerifiedLiveTarget { .. }) => {
                current_state
            }
            (RouteState::VerifiedLiveTarget { .. }, _) => RouteState::StaleEvidence {
                reason: StaleReason::TargetVanished,
            },
            (RouteState::SafeResumeCopyFallback { .. }, RouteState::VerifiedLiveTarget { .. }) => {
                // A live target appeared while the copy fallback was pending:
                // never offer a resume copy that could duplicate it.
                current_state
            }
            _ => current_state,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_ui::RequestProof;

    fn process(pid: u32, parent: u32, start: u64) -> ProcessRecord {
        ProcessRecord { pid, parent, start }
    }

    fn pane(pane: &str, pane_pid: u32) -> LocalPane {
        LocalPane {
            pane: pane.into(),
            pane_pid,
        }
    }

    fn request(source: &str, session: &str, event: &str) -> RequestEntry {
        RequestEntry {
            owner: WorkAnchor {
                source: source.into(),
                session: session.into(),
                worker: None,
                turn: Some("turn".into()),
            },
            event_id: event.into(),
            revision: 0,
            timestamp: 10,
            reason: "approval".into(),
            kind: None,
            command: None,
            seen: false,
            proof: RequestProof {
                history_identity: Some("history-a".into()),
                snapshot_id: 7.into(),
            },
        }
    }

    #[test]
    fn route_state_offers_only_one_action_per_verified_route_or_explicit_fallback() {
        let target = LiveTarget {
            pane: "%3".into(),
            pane_pid: 80,
            process_pid: 100,
            process_start: 5,
        };
        let verified = route_state_from_probe(
            ProbeOutcome::Verified(target.clone()),
            Some(ResumeRuntime::Codex),
        );
        let actions = verified.actions(Some("Codex"));
        assert!(actions.locate);
        assert!(!actions.copy_resume);
        assert!(actions.launch_label.is_none());
        assert_eq!(verified.message(), "Verified unique live tmux target.");

        let fallback =
            route_state_from_probe(ProbeOutcome::NoCandidate, Some(ResumeRuntime::Codex));
        let actions = fallback.actions(Some("Codex"));
        assert!(!actions.locate);
        assert!(actions.copy_resume);
        assert_eq!(actions.launch_label.as_deref(), Some("Codex"));
        assert!(fallback.message().contains("copy only"));

        let ambiguous = route_state_from_probe(
            ProbeOutcome::Ambiguous { candidates: 2 },
            Some(ResumeRuntime::Codex),
        );
        let actions = ambiguous.actions(Some("Codex"));
        assert!(!actions.locate);
        assert!(!actions.copy_resume);
        assert!(ambiguous.message().contains("ambiguous"));
        assert!(ambiguous.is_ambiguous());

        let no_copy = route_state_from_probe(ProbeOutcome::NoCandidate, None);
        let actions = no_copy.actions(Some("Kiro"));
        assert!(!actions.locate);
        assert!(!actions.copy_resume);
        assert_eq!(actions.launch_label.as_deref(), Some("Kiro"));
        assert!(no_copy.message().contains("no safe resume-copy fallback"));
        assert!(no_copy.message().contains("unavailable"));

        let stale = route_state_from_probe(
            ProbeOutcome::Stale(StaleReason::TargetVanished),
            Some(ResumeRuntime::Codex),
        );
        let actions = stale.actions(Some("Codex"));
        assert!(!actions.locate);
        assert!(!actions.copy_resume);
        assert!(actions.launch_label.is_none());
        assert!(stale.is_stale());
        assert!(stale.message().contains("disappeared"));
    }

    #[test]
    fn no_tmux_and_unsupported_platform_stay_unavailable_with_safe_copy_only_when_supported() {
        assert_eq!(
            TmuxFailure::Missing.limitation(),
            PlatformLimitation::NoTmux
        );
        assert_eq!(
            TmuxFailure::Failed.limitation(),
            PlatformLimitation::TmuxProbeFailed
        );
        let missing = route_state_from_probe(
            ProbeOutcome::Unavailable(TmuxFailure::Missing.limitation()),
            Some(ResumeRuntime::Codex),
        );
        assert!(matches!(
            missing,
            RouteState::UnavailablePlatform {
                reason: PlatformLimitation::NoTmux,
                copy_fallback: Some(ResumeRuntime::Codex)
            }
        ));
        for reason in [
            PlatformLimitation::NoTmux,
            PlatformLimitation::UnsupportedOs,
        ] {
            let state = route_state_from_probe(
                ProbeOutcome::Unavailable(reason),
                Some(ResumeRuntime::Claude),
            );
            let actions = state.actions(Some("Claude Code"));
            assert!(!actions.locate);
            assert!(actions.copy_resume);
            assert_eq!(actions.launch_label.as_deref(), Some("Claude Code"));
            assert!(matches!(
                state,
                RouteState::UnavailablePlatform {
                    copy_fallback: Some(ResumeRuntime::Claude),
                    ..
                }
            ));
            assert!(state.message().to_lowercase().contains("available"));

            let kiro = route_state_from_probe(ProbeOutcome::Unavailable(reason), None);
            let actions = kiro.actions(Some("Kiro"));
            assert!(!actions.locate);
            assert!(!actions.copy_resume);
            assert_eq!(actions.launch_label.as_deref(), Some("Kiro"));
        }
    }

    #[test]
    fn duplicate_targets_and_duplicate_roots_stay_ambiguous() {
        let roots = BTreeSet::from([100]);
        let processes = BTreeMap::from([
            (100, process(100, 90, 5)),
            (90, process(90, 80, 6)),
            (80, process(80, 1, 7)),
            (50, process(50, 40, 8)),
        ]);
        assert_eq!(
            resolve_local_target(&roots, &processes, &[pane("%3", 80)]),
            ProbeOutcome::Verified(LiveTarget {
                pane: "%3".into(),
                pane_pid: 80,
                process_pid: 100,
                process_start: 5,
            })
        );
        assert_eq!(
            resolve_local_target(&roots, &processes, &[pane("%3", 80), pane("%4", 90)]),
            ProbeOutcome::Ambiguous { candidates: 2 }
        );
        // Two matching roots in the same pane are not a unique target either.
        let two_roots = BTreeSet::from([100, 101]);
        let mut duplicated = processes.clone();
        duplicated.insert(101, process(101, 90, 9));
        assert_eq!(
            resolve_local_target(&two_roots, &duplicated, &[pane("%3", 80)]),
            ProbeOutcome::Ambiguous { candidates: 2 }
        );
        // Malformed pane ids and unrelated panes are never candidates.
        assert_eq!(
            resolve_local_target(&roots, &processes, &[pane("3", 80)]),
            ProbeOutcome::NoCandidate
        );
        assert_eq!(
            resolve_local_target(&roots, &processes, &[pane("%4", 50)]),
            ProbeOutcome::NoCandidate
        );
    }

    #[test]
    fn vanished_and_replaced_targets_are_stale_evidence() {
        let target = LiveTarget {
            pane: "%3".into(),
            pane_pid: 80,
            process_pid: 100,
            process_start: 5,
        };
        let record = process(100, 90, 5);
        assert_eq!(
            verify_local_target(&target, true, Some(record), Some(80)),
            Ok(())
        );
        assert_eq!(
            verify_local_target(&target, true, None, Some(80)),
            Err(StaleReason::TargetVanished)
        );
        assert_eq!(
            verify_local_target(&target, true, Some(record), None),
            Err(StaleReason::TargetVanished)
        );
        // Replaced session process (same pid, new start time) is never reused.
        assert_eq!(
            verify_local_target(&target, true, Some(process(100, 90, 6)), Some(80)),
            Err(StaleReason::TargetReplaced)
        );
        assert_eq!(
            verify_local_target(&target, false, Some(record), Some(80)),
            Err(StaleReason::TargetReplaced)
        );
        // Replaced pane process.
        assert_eq!(
            verify_local_target(&target, true, Some(record), Some(81)),
            Err(StaleReason::TargetReplaced)
        );
    }

    #[test]
    fn two_identical_sessions_on_different_sources_never_share_a_handoff_identity() {
        let codex = request("harness.codex.local", "session-22", "request");
        let claude = request("harness.claude.local", "session-22", "request");
        let codex_identity = HandoffIdentity::of(None, &codex);
        assert_eq!(codex_identity.recheck(None, &codex), Ok(()));
        assert_eq!(
            codex_identity.recheck(None, &claude),
            Err(StaleReason::RequestChanged)
        );
        // Same source and session but a replaced session snapshot/history is stale.
        let mut replaced_history = codex.clone();
        replaced_history.proof.history_identity = Some("history-b".into());
        assert_eq!(
            codex_identity.recheck(None, &replaced_history),
            Err(StaleReason::HistoryReplaced)
        );
        let mut replaced_snapshot = codex.clone();
        replaced_snapshot.proof.snapshot_id = 8.into();
        assert_eq!(
            codex_identity.recheck(None, &replaced_snapshot),
            Err(StaleReason::SnapshotMismatch)
        );
        let mut superseded = codex.clone();
        superseded.revision = 1;
        assert_eq!(
            codex_identity.recheck(None, &superseded),
            Err(StaleReason::RequestChanged)
        );
        // Receiver replacement or a handoff prepared for another receiver is stale.
        assert_eq!(
            codex_identity.recheck(Some("receiver-a"), &codex),
            Err(StaleReason::ReceiverIdentityChanged)
        );
        let receiver_bound = HandoffIdentity::of(Some("receiver-a"), &codex);
        assert_eq!(receiver_bound.recheck(Some("receiver-a"), &codex), Ok(()));
        assert_eq!(
            receiver_bound.recheck(Some("receiver-b"), &codex),
            Err(StaleReason::ReceiverIdentityChanged)
        );
        assert_eq!(
            receiver_bound.recheck(None, &codex),
            Err(StaleReason::ReceiverIdentityChanged)
        );
    }

    #[test]
    fn pending_handoff_rechecks_request_receiver_and_current_target_before_presentation() {
        let current = request("harness.codex.local", "session-22", "request");
        let target = LiveTarget {
            pane: "%3".into(),
            pane_pid: 80,
            process_pid: 100,
            process_start: 5,
        };
        let verified = RouteState::VerifiedLiveTarget {
            target: target.clone(),
        };
        let pending = PendingHandoff::capture(Some("receiver-a"), &current, verified.clone());
        assert_eq!(
            pending.confirm(Some("receiver-a"), &current, verified.clone()),
            verified
        );
        // A new owner cannot receive the response.
        let other = request("harness.claude.local", "session-22", "request");
        assert_eq!(
            pending.confirm(Some("receiver-a"), &other, verified.clone()),
            RouteState::StaleEvidence {
                reason: StaleReason::RequestChanged
            }
        );
        // Receiver identity replacement is stale.
        assert_eq!(
            pending.confirm(Some("receiver-b"), &current, verified.clone()),
            RouteState::StaleEvidence {
                reason: StaleReason::ReceiverIdentityChanged
            }
        );
        // A replaced pane target is stale rather than silently retargeted.
        let replaced = RouteState::VerifiedLiveTarget {
            target: LiveTarget {
                process_start: 6,
                ..target.clone()
            },
        };
        assert_eq!(
            pending.confirm(Some("receiver-a"), &current, replaced),
            RouteState::StaleEvidence {
                reason: StaleReason::TargetReplaced
            }
        );
        // A live target that appeared before a copy fallback is preferred over
        // copying a resume command into a possibly live session.
        let fallback = PendingHandoff::capture(
            None,
            &current,
            RouteState::SafeResumeCopyFallback {
                runtime: ResumeRuntime::Codex,
            },
        );
        let live = RouteState::VerifiedLiveTarget { target };
        assert_eq!(fallback.confirm(None, &current, live.clone()), live);
        // A verified target that vanished before presentation is stale; it
        // never silently switches to a different route.
        let vanished = PendingHandoff::capture(Some("receiver-a"), &current, live);
        assert_eq!(
            vanished.confirm(
                Some("receiver-a"),
                &current,
                RouteState::SafeResumeCopyFallback {
                    runtime: ResumeRuntime::Codex,
                },
            ),
            RouteState::StaleEvidence {
                reason: StaleReason::TargetVanished
            }
        );
    }

    #[test]
    fn state_messages_and_debug_never_include_command_or_payload_text() {
        let current = request("harness.codex.local", "session-22", "request");
        let mut marked = current.clone();
        marked.command = Some("SECRET_COMMAND".into());
        marked.reason = "approval".into();
        let state = route_state_from_probe(ProbeOutcome::NoCandidate, Some(ResumeRuntime::Codex));
        let message = format!("{state:?} {}", state.message());
        assert!(!message.contains("SECRET_COMMAND"));
        assert!(!message.contains("session-22"));
        let identity = HandoffIdentity::of(None, &marked);
        let debug = format!("{identity:?}");
        assert!(!debug.contains("SECRET_COMMAND"));
    }
}
