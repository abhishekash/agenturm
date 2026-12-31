//! Pure refresh policy for decision-first Home and the classic roster.
//!
//! The history watcher coalesces every committed change into a wake. This
//! coordinator turns those wakes, explicit manual refreshes and the classic
//! roster timer into at most one visible refresh at a time, with a generation
//! fence for late completions. It performs no I/O and reads no clock on its
//! own: callers supply the frame time through [`RefreshContext`].

use std::time::{Duration, Instant};

/// Existing classic roster auto-refresh cadence.
const CLASSIC_ROSTER_REFRESH_INTERVAL: Duration = Duration::from_secs(3);

/// Which Home surface is currently visible.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HomeRefreshMode {
    DecisionHome,
    ClassicRoster,
    SavedArchive,
}

/// The single refresh action a frame may start.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RefreshAction {
    None,
    RefreshDecisionHome,
    RefreshRoster,
}

/// Per-frame conditions relevant to refresh policy. All fields are inputs;
/// the coordinator never keeps a copy of the view state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RefreshContext {
    pub now: Instant,
    pub mode: HomeRefreshMode,
    pub home_in_flight: bool,
    pub roster_in_flight: bool,
    pub paused: bool,
    pub manual_due: bool,
    pub blocked_by_other_view: bool,
}

/// Coalescing and generation-fence state for Home refreshes.
///
/// Lifecycle contract for callers:
/// - Call [`note_history_change`](Self::note_history_change) whenever the
///   committed-history watcher wakes.
/// - Call [`note_manual_refresh`](Self::note_manual_refresh) on explicit `R`
///   (or set `manual_due` for one frame).
/// - Call [`decide`](Self::decide) once per frame with the active view state.
/// - When `decide` returns an action, submit that request and call
///   [`request_started`](Self::request_started) with its generation.
/// - On completion call [`request_finished`](Self::request_finished) with the
///   response generation and whether the caller applied the response.
#[derive(Debug, Default)]
pub struct DecisionRefreshCoordinator {
    pending_wake: bool,
    pending_manual: bool,
    /// Rising-edge memory for `RefreshContext::manual_due`, so reusing the
    /// same context value does not start a new manual refresh every frame.
    context_manual_seen: bool,
    in_flight_generation: Option<u64>,
    last_roster_refresh: Option<Instant>,
}

impl DecisionRefreshCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a committed-history wake. Bursts collapse into one pending flag,
    /// including wakes that arrive while a refresh is in flight.
    pub fn note_history_change(&mut self) {
        self.pending_wake = true;
    }

    /// Record an explicit operator refresh request. It is honored once a
    /// current request is not in flight, even while auto-refresh is paused.
    pub fn note_manual_refresh(&mut self) {
        self.pending_manual = true;
    }

    /// Whether a committed-history wake is waiting to be served. A wake that
    /// arrived during an in-flight request remains pending as the single
    /// follow-up; it is cleared only once an action is issued, ignored by the
    /// saved archive, or denied by a stale request lifecycle.
    pub fn has_pending_wake(&self) -> bool {
        self.pending_wake
    }

    /// Whether a request generation is currently fenced in flight.
    pub fn is_in_flight(&self) -> bool {
        self.in_flight_generation.is_some()
    }

    /// Decide the one refresh action (if any) to start for this frame.
    ///
    /// Decision Home refreshes for history wakes or explicit manual refreshes
    /// and never requests a roster load. Saved Archive also refreshes on a
    /// committed-history wake or explicit manual refresh, but has no periodic
    /// polling so an unchanged archive stays idle. Classic Roster keeps its
    /// throttled periodic/wake behavior and honors burst wakes immediately (as
    /// the existing roster signal did), subject to the same three-second
    /// cadence for periodic and post-refresh polling.
    pub fn decide(&mut self, context: &RefreshContext) -> RefreshAction {
        if context.manual_due && !self.context_manual_seen {
            self.pending_manual = true;
        }
        self.context_manual_seen = context.manual_due;

        let any_in_flight = self.in_flight_generation.is_some()
            || context.home_in_flight
            || context.roster_in_flight;
        if any_in_flight || context.blocked_by_other_view {
            // Keep both the wake and manual intent for a later eligible frame.
            return RefreshAction::None;
        }

        let manual = self.pending_manual;
        match context.mode {
            HomeRefreshMode::SavedArchive => {
                // Saved archives refresh only on an admitted commit or manual
                // request; no periodic polling means unchanged archives idle.
                if !manual && context.paused {
                    return RefreshAction::None;
                }
                if manual || self.pending_wake {
                    self.pending_manual = false;
                    self.pending_wake = false;
                    RefreshAction::RefreshDecisionHome
                } else {
                    RefreshAction::None
                }
            }
            HomeRefreshMode::DecisionHome => {
                if !manual && context.paused {
                    return RefreshAction::None;
                }
                if manual || self.pending_wake {
                    self.pending_manual = false;
                    self.pending_wake = false;
                    RefreshAction::RefreshDecisionHome
                } else {
                    RefreshAction::None
                }
            }
            HomeRefreshMode::ClassicRoster => {
                if !manual && context.paused {
                    return RefreshAction::None;
                }
                if manual || self.pending_wake {
                    self.pending_manual = false;
                    self.pending_wake = false;
                    self.last_roster_refresh = Some(context.now);
                    return RefreshAction::RefreshRoster;
                }
                if self.roster_periodic_due(context.now) {
                    self.last_roster_refresh = Some(context.now);
                    RefreshAction::RefreshRoster
                } else {
                    RefreshAction::None
                }
            }
        }
    }

    /// Record the generation of the request that was just submitted. Starting
    /// a newer generation supersedes an older in-flight generation, whose
    /// eventual completion the fence rejects.
    pub fn request_started(&mut self, generation: u64) {
        self.in_flight_generation = Some(generation);
    }

    /// Fence a completion by generation and clear the in-flight slot.
    ///
    /// Returns `true` only when `generation` is the current in-flight request
    /// and the caller applied its response. Stale, duplicate, out-of-order and
    /// unapplied completions return `false`; lock-step stale or duplicate
    /// completions leave the active generation untouched. A current completion
    /// is always consumed, clearing the in-flight slot so a pending wake can
    /// produce at most one follow-up refresh on the next `decide`.
    pub fn request_finished(&mut self, generation: u64, applied: bool) -> bool {
        if self.in_flight_generation != Some(generation) {
            return false;
        }
        self.in_flight_generation = None;
        applied
    }

    fn roster_periodic_due(&self, now: Instant) -> bool {
        self.last_roster_refresh.is_none_or(|last| {
            now.saturating_duration_since(last) >= CLASSIC_ROSTER_REFRESH_INTERVAL
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(mode: HomeRefreshMode, now: Instant) -> RefreshContext {
        RefreshContext {
            now,
            mode,
            home_in_flight: false,
            roster_in_flight: false,
            paused: false,
            manual_due: false,
            blocked_by_other_view: false,
        }
    }

    #[test]
    fn burst_history_wakes_coalesce_into_one_decision_home_refresh() {
        let mut coordinator = DecisionRefreshCoordinator::new();
        let now = Instant::now();
        let ctx = context(HomeRefreshMode::DecisionHome, now);

        assert!(!coordinator.has_pending_wake());
        for _ in 0..128 {
            coordinator.note_history_change();
        }
        assert!(coordinator.has_pending_wake());
        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshDecisionHome);
        assert!(!coordinator.has_pending_wake());
        assert_eq!(coordinator.decide(&ctx), RefreshAction::None);
    }

    #[test]
    fn one_refresh_per_committed_change_and_no_periodic_decision_home_polling() {
        let mut coordinator = DecisionRefreshCoordinator::new();
        let base = Instant::now();

        for generation in 1..=5 {
            coordinator.note_history_change();
            let ctx = context(HomeRefreshMode::DecisionHome, base);
            assert_eq!(
                coordinator.decide(&ctx),
                RefreshAction::RefreshDecisionHome,
                "change {generation}"
            );
            coordinator.request_started(generation);
            assert!(coordinator.request_finished(generation, true));
            assert_eq!(coordinator.decide(&ctx), RefreshAction::None);
        }

        // No wake and no manual request: advancing time must not poll.
        let later = context(
            HomeRefreshMode::DecisionHome,
            base + Duration::from_secs(24 * 60 * 60),
        );
        assert_eq!(coordinator.decide(&later), RefreshAction::None);
        assert_eq!(coordinator.decide(&later), RefreshAction::None);
    }

    #[test]
    fn wake_during_in_flight_coalesces_into_at_most_one_follow_up() {
        let mut coordinator = DecisionRefreshCoordinator::new();
        let now = Instant::now();
        let ctx = context(HomeRefreshMode::DecisionHome, now);

        coordinator.note_history_change();
        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshDecisionHome);
        coordinator.request_started(1);

        for _ in 0..64 {
            coordinator.note_history_change();
        }
        assert!(coordinator.has_pending_wake());
        let mut in_flight = ctx;
        in_flight.home_in_flight = true;
        assert_eq!(coordinator.decide(&in_flight), RefreshAction::None);
        assert!(coordinator.has_pending_wake());
        assert!(coordinator.request_finished(1, true));

        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshDecisionHome);
        coordinator.request_started(2);
        assert!(!coordinator.has_pending_wake());
        assert_eq!(coordinator.decide(&ctx), RefreshAction::None);
        assert!(coordinator.request_finished(2, true));
        assert_eq!(coordinator.decide(&ctx), RefreshAction::None);
    }

    #[test]
    fn saved_archive_refreshes_on_wake_but_never_polls_unchanged_time() {
        let mut coordinator = DecisionRefreshCoordinator::new();
        let base = Instant::now();
        let ctx = context(HomeRefreshMode::SavedArchive, base);

        for seconds in [1, 3, 60, 86_400] {
            let later = context(
                HomeRefreshMode::SavedArchive,
                base + Duration::from_secs(seconds),
            );
            assert_eq!(coordinator.decide(&later), RefreshAction::None);
        }

        coordinator.note_history_change();
        assert!(coordinator.has_pending_wake());
        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshDecisionHome);
        assert!(!coordinator.has_pending_wake());
        coordinator.request_started(1);
        assert!(coordinator.request_finished(1, true));

        coordinator.note_manual_refresh();
        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshDecisionHome);
        coordinator.request_started(2);
        assert!(coordinator.request_finished(2, true));
        assert_eq!(coordinator.decide(&ctx), RefreshAction::None);
    }

    #[test]
    fn saved_archive_honors_manual_refresh_when_not_in_flight_and_queues_one() {
        let mut coordinator = DecisionRefreshCoordinator::new();
        let now = Instant::now();
        let mut ctx = context(HomeRefreshMode::SavedArchive, now);
        ctx.home_in_flight = true;
        coordinator.note_manual_refresh();
        assert_eq!(coordinator.decide(&ctx), RefreshAction::None);

        ctx.home_in_flight = false;
        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshDecisionHome);
        coordinator.request_started(1);
        coordinator.note_manual_refresh();
        coordinator.note_manual_refresh();
        assert_eq!(coordinator.decide(&ctx), RefreshAction::None);
        assert!(coordinator.request_finished(1, true));
        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshDecisionHome);
        coordinator.request_started(2);
        assert_eq!(coordinator.decide(&ctx), RefreshAction::None);
        assert!(coordinator.request_finished(2, true));
        assert_eq!(coordinator.decide(&ctx), RefreshAction::None);
    }

    #[test]
    fn classic_roster_preserves_throttled_periodic_and_immediate_wake_refresh() {
        let mut coordinator = DecisionRefreshCoordinator::new();
        let base = Instant::now();

        // A fresh classic roster has no prior refresh timestamp, matching the
        // existing initial `refresh_after = Instant::now()` behaviour.
        let start = context(HomeRefreshMode::ClassicRoster, base);
        assert_eq!(coordinator.decide(&start), RefreshAction::RefreshRoster);
        coordinator.request_started(1);
        assert!(coordinator.request_finished(1, true));

        let too_soon = context(
            HomeRefreshMode::ClassicRoster,
            base + Duration::from_secs(2),
        );
        assert_eq!(coordinator.decide(&too_soon), RefreshAction::None);

        let due = context(
            HomeRefreshMode::ClassicRoster,
            base + CLASSIC_ROSTER_REFRESH_INTERVAL,
        );
        assert_eq!(coordinator.decide(&due), RefreshAction::RefreshRoster);
        coordinator.request_started(2);
        assert!(coordinator.request_finished(2, true));

        // A committed-history wake bypasses the throttle, as before.
        let shortly_after = context(
            HomeRefreshMode::ClassicRoster,
            base + CLASSIC_ROSTER_REFRESH_INTERVAL + Duration::from_millis(15),
        );
        coordinator.note_history_change();
        assert_eq!(
            coordinator.decide(&shortly_after),
            RefreshAction::RefreshRoster
        );
        coordinator.request_started(3);
        assert!(coordinator.request_finished(3, true));

        let again_too_soon = context(
            HomeRefreshMode::ClassicRoster,
            base + CLASSIC_ROSTER_REFRESH_INTERVAL + Duration::from_secs(1),
        );
        assert_eq!(coordinator.decide(&again_too_soon), RefreshAction::None);
    }

    #[test]
    fn classic_roster_manual_refresh_is_honored_while_paused() {
        let mut coordinator = DecisionRefreshCoordinator::new();
        let now = Instant::now();
        let mut ctx = context(HomeRefreshMode::ClassicRoster, now);
        ctx.paused = true;

        coordinator.note_history_change();
        assert_eq!(coordinator.decide(&ctx), RefreshAction::None);
        assert!(coordinator.has_pending_wake());
        coordinator.note_manual_refresh();
        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshRoster);
        assert!(!coordinator.has_pending_wake());
        coordinator.request_started(1);
        assert!(coordinator.request_finished(1, true));

        coordinator.note_history_change();
        assert_eq!(coordinator.decide(&ctx), RefreshAction::None);
        assert!(coordinator.has_pending_wake());
        ctx.paused = false;
        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshRoster);
        assert!(!coordinator.has_pending_wake());
    }

    #[test]
    fn decision_home_never_requests_roster_refresh() {
        let mut coordinator = DecisionRefreshCoordinator::new();
        let base = Instant::now();
        let modes = [HomeRefreshMode::DecisionHome, HomeRefreshMode::SavedArchive];

        for mode in modes {
            let mut ctx = context(mode, base);
            coordinator.note_history_change();
            coordinator.note_manual_refresh();
            let action = coordinator.decide(&ctx);
            assert_ne!(action, RefreshAction::RefreshRoster, "{mode:?}");
            coordinator.request_started(1);
            assert!(coordinator.request_finished(1, true));

            coordinator.note_history_change();
            ctx.now = base + Duration::from_secs(10);
            assert_ne!(coordinator.decide(&ctx), RefreshAction::RefreshRoster);
        }
        let ctx = context(HomeRefreshMode::DecisionHome, base);
        assert_eq!(coordinator.decide(&ctx), RefreshAction::None);
    }

    #[test]
    fn paused_and_blocked_suppress_starts_without_dropping_pending_wake() {
        for mode in [
            HomeRefreshMode::DecisionHome,
            HomeRefreshMode::ClassicRoster,
        ] {
            let mut coordinator = DecisionRefreshCoordinator::new();
            let now = Instant::now();
            let mut ctx = context(mode, now);
            ctx.paused = true;
            coordinator.note_history_change();
            assert_eq!(coordinator.decide(&ctx), RefreshAction::None, "{mode:?}");
            assert!(coordinator.has_pending_wake(), "{mode:?}");
            ctx.now = now + Duration::from_secs(30);
            assert_eq!(coordinator.decide(&ctx), RefreshAction::None, "{mode:?}");
            assert!(coordinator.has_pending_wake(), "{mode:?}");

            ctx.paused = false;
            ctx.blocked_by_other_view = true;
            assert_eq!(coordinator.decide(&ctx), RefreshAction::None, "{mode:?}");
            assert!(coordinator.has_pending_wake(), "{mode:?}");

            ctx.blocked_by_other_view = false;
            let expected = match mode {
                HomeRefreshMode::DecisionHome => RefreshAction::RefreshDecisionHome,
                HomeRefreshMode::ClassicRoster => RefreshAction::RefreshRoster,
                HomeRefreshMode::SavedArchive => unreachable!(),
            };
            assert_eq!(coordinator.decide(&ctx), expected, "{mode:?}");
            assert!(!coordinator.has_pending_wake(), "{mode:?}");
        }
    }

    #[test]
    fn manual_refresh_is_honored_while_paused_and_queued_while_in_flight() {
        let mut coordinator = DecisionRefreshCoordinator::new();
        let now = Instant::now();
        let mut ctx = context(HomeRefreshMode::DecisionHome, now);

        ctx.paused = true;
        coordinator.note_manual_refresh();
        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshDecisionHome);
        coordinator.request_started(1);
        assert!(coordinator.request_finished(1, true));

        ctx.paused = false;
        ctx.home_in_flight = true;
        coordinator.note_manual_refresh();
        assert_eq!(coordinator.decide(&ctx), RefreshAction::None);
        ctx.home_in_flight = false;
        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshDecisionHome);
        coordinator.request_started(2);
        assert!(coordinator.request_finished(2, true));
    }

    #[test]
    fn blocked_other_view_queues_manual_refresh_until_unblocked() {
        let mut coordinator = DecisionRefreshCoordinator::new();
        let now = Instant::now();
        let mut ctx = context(HomeRefreshMode::DecisionHome, now);
        ctx.blocked_by_other_view = true;
        coordinator.note_manual_refresh();
        assert_eq!(coordinator.decide(&ctx), RefreshAction::None);
        ctx.blocked_by_other_view = false;
        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshDecisionHome);
    }

    #[test]
    fn context_manual_due_edge_triggers_once_even_if_same_context_is_reused() {
        let mut coordinator = DecisionRefreshCoordinator::new();
        let now = Instant::now();
        let mut ctx = context(HomeRefreshMode::SavedArchive, now);
        ctx.manual_due = true;
        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshDecisionHome);
        coordinator.request_started(1);
        assert!(coordinator.request_finished(1, true));
        // The same value still says manual_due=true; it is not a new edge.
        assert_eq!(coordinator.decide(&ctx), RefreshAction::None);

        ctx.manual_due = false;
        assert_eq!(coordinator.decide(&ctx), RefreshAction::None);
        ctx.manual_due = true;
        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshDecisionHome);
    }

    #[test]
    fn stale_duplicate_and_out_of_order_completions_are_rejected() {
        let mut coordinator = DecisionRefreshCoordinator::new();

        assert!(!coordinator.request_finished(1, true));
        assert!(!coordinator.is_in_flight());

        coordinator.request_started(10);
        assert!(coordinator.is_in_flight());
        assert!(!coordinator.request_finished(9, true));
        assert!(!coordinator.request_finished(11, true));
        assert!(
            coordinator.is_in_flight(),
            "stale completion must not clear active"
        );
        assert!(coordinator.request_finished(10, true));
        assert!(!coordinator.is_in_flight());

        // Duplicate and late completions after a valid finish.
        assert!(!coordinator.request_finished(10, true));
        assert!(!coordinator.request_finished(10, false));

        // A newer generation supersedes the older one.
        coordinator.request_started(20);
        coordinator.request_started(21);
        assert!(!coordinator.request_finished(20, true));
        assert!(coordinator.is_in_flight());
        assert!(coordinator.request_finished(21, true));
        assert!(!coordinator.request_finished(20, true));
        assert!(!coordinator.request_finished(21, true));
    }

    #[test]
    fn unapplied_current_completion_clears_in_flight_but_reports_false() {
        let mut coordinator = DecisionRefreshCoordinator::new();
        let now = Instant::now();
        let ctx = context(HomeRefreshMode::DecisionHome, now);

        coordinator.note_history_change();
        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshDecisionHome);
        coordinator.request_started(1);
        coordinator.note_history_change();
        assert!(!coordinator.request_finished(1, false));
        assert!(!coordinator.is_in_flight());
        assert!(coordinator.has_pending_wake());
        assert_eq!(coordinator.decide(&ctx), RefreshAction::RefreshDecisionHome);
        coordinator.request_started(2);
        assert!(coordinator.request_finished(2, true));
    }
}
