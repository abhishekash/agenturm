//! First-visit useful status and deferred optional local tracing setup.
//!
//! The first visit must show useful status or content before asking anything
//! about local tracing. This module is provider-neutral and carries no settings
//! I/O: it owns the distinct status states, their single recovery action and
//! the one-way gate that allows the caller to ask the existing picker for an
//! optional setup offer after a useful frame was presented. Skipping, deferring
//! and remembering preferences stay with the picker and its [`crate::tracing_setup::Setup`]
//! owner; nothing here writes harness settings.

use crate::theme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};

const MAX_DIAGNOSTIC_CHARS: usize = 120;

/// Distinct useful states the first visit can present instead of a setup wall.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FirstVisitState {
    Discovering,
    Empty,
    Unavailable,
    Stale,
    Filtered,
    SavedOnly,
}

/// Closed recovery action kind. Every state exposes exactly one action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryKind {
    Refresh,
    Retry,
    ClearFilters,
}

/// The one typed recovery action advertised with a status state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RecoveryAction {
    pub kind: RecoveryKind,
    pub key: char,
    pub label: &'static str,
}

impl RecoveryAction {
    pub fn hint(self) -> String {
        format!("{} {}", self.key, self.label)
    }
}

/// Explicit caller facts for the current page. No state is inferred from raw
/// provider identifiers or private payloads.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ContentFacts {
    /// The initial history read is in flight without usable rows yet.
    pub reading: bool,
    /// Live discovery/collection is still running.
    pub discovering: bool,
    /// The session history could not be read.
    pub unavailable: bool,
    /// Shown saved history is older than live sources or incomplete.
    pub stale: bool,
    /// Search or roster filters are active.
    pub filtered: bool,
    /// This is an explicit saved database or remote-limited view without live
    /// discovery.
    pub saved_only: bool,
    /// Sessions present in the loaded page before display filters.
    pub loaded_rows: usize,
    /// Sessions visible after display filters.
    pub visible_rows: usize,
}

impl FirstVisitState {
    /// Choose one distinct state from explicit caller facts. Returns `None`
    /// when visible content itself is the useful result.
    ///
    /// Precedence keeps a hard read failure first, then hidden loaded rows,
    /// then explicit saved-only/stale views, then live discovery and finally
    /// a genuinely empty collection.
    pub fn classify(facts: ContentFacts) -> Option<Self> {
        if facts.unavailable {
            return Some(Self::Unavailable);
        }
        if facts.filtered && facts.loaded_rows > 0 && facts.visible_rows == 0 {
            return Some(Self::Filtered);
        }
        if facts.saved_only {
            return Some(Self::SavedOnly);
        }
        if facts.stale {
            return Some(Self::Stale);
        }
        if facts.discovering || (facts.reading && facts.loaded_rows == 0) {
            return Some(Self::Discovering);
        }
        if facts.loaded_rows == 0 && facts.visible_rows == 0 {
            return Some(Self::Empty);
        }
        None
    }

    pub fn headline(self) -> &'static str {
        match self {
            Self::Discovering => "Discovering sessions",
            Self::Empty => "No sessions collected yet",
            Self::Unavailable => "Session history unavailable",
            Self::Stale => "Showing saved history",
            Self::Filtered => "No sessions match this view",
            Self::SavedOnly => "Saved history only",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Self::Discovering => {
                "Looking for recent local agent activity. Saved history stays readable."
            }
            Self::Empty => {
                "No local agent sessions were found on this page. Local tracing is optional."
            }
            Self::Unavailable => {
                "The session history could not be read. Retry the read; diagnostics stay separate."
            }
            Self::Stale => {
                "This page is older than live sources. Refresh to check for newer records."
            }
            Self::Filtered => "Sessions are loaded, but the current search or filters hide them.",
            Self::SavedOnly => {
                "Live discovery is disabled for this saved database. Saved records stay readable."
            }
        }
    }

    /// Exactly one recovery action for this state.
    pub fn recovery(self) -> RecoveryAction {
        match self {
            Self::Discovering => RecoveryAction {
                kind: RecoveryKind::Refresh,
                key: 'R',
                label: "Refresh",
            },
            Self::Empty => RecoveryAction {
                kind: RecoveryKind::Refresh,
                key: 'R',
                label: "Refresh",
            },
            Self::Unavailable => RecoveryAction {
                kind: RecoveryKind::Retry,
                key: 'R',
                label: "Retry",
            },
            Self::Stale => RecoveryAction {
                kind: RecoveryKind::Refresh,
                key: 'R',
                label: "Refresh",
            },
            Self::Filtered => RecoveryAction {
                kind: RecoveryKind::ClearFilters,
                key: 'a',
                label: "Clear filters",
            },
            Self::SavedOnly => RecoveryAction {
                kind: RecoveryKind::Refresh,
                key: 'R',
                label: "Refresh saved history",
            },
        }
    }
}

/// Optional local tracing offer phase. It never blocks the first useful frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupOffer {
    /// Interactive setup is not offered on this launch.
    Unavailable,
    /// A previous preference already answered setup for this install.
    Remembered,
    /// Waiting for a useful status or content frame to be presented.
    WaitingForValue,
    /// Useful content was presented; the caller may ask the picker once.
    Ready,
    /// The caller handed the optional offer to the picker.
    Requested,
    /// Deferred for this session without writing a preference.
    Later,
    /// Skipped; the picker's `remember()` preference is owned by the picker.
    Skipped,
}

/// Small pure state holder for the first visit. The caller renders status or
/// content, reports that presentation and then may hand one optional offer to
/// the existing picker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FirstVisit {
    content: Option<FirstVisitState>,
    diagnostic: Option<String>,
    offer: SetupOffer,
    value_presented: bool,
}

impl FirstVisit {
    /// `setup_available` is true only when this launch has the interactive
    /// picker setup control. Nothing is offered until a useful frame is seen.
    pub fn new(setup_available: bool) -> Self {
        Self::with_first_launch(setup_available, true)
    }

    /// Allow wiring that already knows the stored preference marker to honor
    /// it before any offer is requested.
    pub fn with_first_launch(setup_available: bool, first_launch: bool) -> Self {
        let offer = if !setup_available {
            SetupOffer::Unavailable
        } else if !first_launch {
            SetupOffer::Remembered
        } else {
            SetupOffer::WaitingForValue
        };
        Self {
            content: None,
            diagnostic: None,
            offer,
            value_presented: false,
        }
    }

    /// Observe explicit content facts and replace the useful status. Any
    /// diagnostic must already be safe public copy; it is normalized to one
    /// bounded line before display.
    pub fn observe(
        &mut self,
        facts: ContentFacts,
        diagnostic: Option<&str>,
    ) -> Option<FirstVisitState> {
        self.set_state(FirstVisitState::classify(facts), diagnostic)
    }

    /// Supply a state directly when the caller already classified it.
    pub fn set_status(
        &mut self,
        state: Option<FirstVisitState>,
        diagnostic: Option<&str>,
    ) -> Option<FirstVisitState> {
        self.set_state(state, diagnostic)
    }

    fn set_state(
        &mut self,
        state: Option<FirstVisitState>,
        diagnostic: Option<&str>,
    ) -> Option<FirstVisitState> {
        self.content = state;
        self.diagnostic = diagnostic.and_then(sanitize_diagnostic);
        self.content
    }

    pub fn state(&self) -> Option<FirstVisitState> {
        self.content
    }

    pub fn recovery(&self) -> Option<RecoveryAction> {
        self.content.map(FirstVisitState::recovery)
    }

    pub fn diagnostic(&self) -> Option<&str> {
        self.diagnostic.as_deref()
    }

    /// Compact one-line useful status for an existing view message slot.
    pub fn status_line(&self) -> Option<String> {
        let state = self.content?;
        Some(format!(
            "{} · {}",
            state.headline(),
            state.recovery().hint()
        ))
    }

    /// Supporting detail line, including one safe diagnostic when supplied.
    pub fn detail_line(&self) -> Option<String> {
        let state = self.content?;
        Some(match self.diagnostic.as_deref() {
            Some(diagnostic) => format!("{} · {diagnostic}", state.detail()),
            None => state.detail().to_owned(),
        })
    }

    pub fn offer_state(&self) -> SetupOffer {
        self.offer
    }

    pub fn value_presented(&self) -> bool {
        self.value_presented
    }

    /// Call only after a frame containing useful status or content was drawn.
    pub fn note_value_presented(&mut self) {
        self.value_presented = true;
        if self.offer == SetupOffer::WaitingForValue {
            self.offer = SetupOffer::Ready;
        }
    }

    pub fn offer_ready(&self) -> bool {
        self.value_presented && self.offer == SetupOffer::Ready
    }

    /// One-shot gate for asking the existing picker for its optional offer.
    /// The picker still checks the remembered first-launch preference and
    /// never writes harness settings without explicit consent.
    pub fn take_offer(&mut self) -> bool {
        if self.offer_ready() {
            self.offer = SetupOffer::Requested;
            true
        } else {
            false
        }
    }

    /// Record an already-stored preference without writing anything.
    pub fn mark_remembered(&mut self) {
        if self.offer != SetupOffer::Unavailable {
            self.offer = SetupOffer::Remembered;
        }
    }

    /// Defer for this session; no preference is written.
    pub fn dismiss_later(&mut self) {
        if matches!(
            self.offer,
            SetupOffer::WaitingForValue | SetupOffer::Ready | SetupOffer::Requested
        ) {
            self.offer = SetupOffer::Later;
        }
    }

    /// Record skip choice; the picker's `remember()` call owns the preference
    /// marker and harness settings stay untouched without consent.
    pub fn mark_skipped(&mut self) {
        if matches!(
            self.offer,
            SetupOffer::WaitingForValue | SetupOffer::Ready | SetupOffer::Requested
        ) {
            self.offer = SetupOffer::Skipped;
        }
    }
}

fn sanitize_diagnostic(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut used = 0usize;
    let mut clipped = false;
    for ch in text.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !out.is_empty() && !out.ends_with(' ') {
                if used >= MAX_DIAGNOSTIC_CHARS {
                    clipped = true;
                    break;
                }
                out.push(' ');
                used += 1;
            }
            continue;
        }
        if used >= MAX_DIAGNOSTIC_CHARS {
            clipped = true;
            break;
        }
        out.push(ch);
        used += 1;
    }
    let mut out = out.trim_end().to_owned();
    if out.is_empty() {
        return None;
    }
    if clipped {
        out.push('…');
    }
    Some(out)
}

/// Draw the useful first-visit status into `area`. The caller positions this
/// below or beside real content; it never draws a modal over useful content.
pub fn draw_status(frame: &mut Frame<'_>, area: Rect, visit: &FirstVisit) {
    let Some(state) = visit.state() else {
        return;
    };
    if area.width == 0 || area.height == 0 {
        return;
    }
    let action = state.recovery();
    let mut lines = vec![Line::from(vec![
        Span::styled(
            state.headline(),
            theme::foreground(theme::palette().text).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("  {}", action.hint()), theme::muted()),
    ])];
    if area.height > 1 {
        lines.push(Line::styled(state.detail(), theme::muted()));
    }
    if area.height > 2
        && let Some(diagnostic) = visit.diagnostic()
    {
        lines.push(Line::styled(
            format!("Diagnostic · {diagnostic}"),
            theme::muted(),
        ));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn facts_for(state: FirstVisitState) -> ContentFacts {
        let mut facts = ContentFacts::default();
        match state {
            FirstVisitState::Discovering => facts.discovering = true,
            FirstVisitState::Empty => {}
            FirstVisitState::Unavailable => facts.unavailable = true,
            FirstVisitState::Stale => facts.stale = true,
            FirstVisitState::Filtered => {
                facts.loaded_rows = 2;
                facts.visible_rows = 0;
                facts.filtered = true;
            }
            FirstVisitState::SavedOnly => facts.saved_only = true,
        }
        facts
    }

    #[test]
    fn distinct_states_each_expose_one_recovery_action() {
        let states = [
            FirstVisitState::Discovering,
            FirstVisitState::Empty,
            FirstVisitState::Unavailable,
            FirstVisitState::Stale,
            FirstVisitState::Filtered,
            FirstVisitState::SavedOnly,
        ];
        let mut headlines = std::collections::BTreeSet::new();
        let mut details = std::collections::BTreeSet::new();
        for state in states {
            assert_eq!(
                FirstVisitState::classify(facts_for(state)),
                Some(state),
                "classification for {state:?}"
            );
            assert!(headlines.insert(state.headline()), "duplicate headline");
            assert!(details.insert(state.detail()), "duplicate detail");
            let action = state.recovery();
            assert!(!action.label.is_empty());
            assert_eq!(action.hint(), format!("{} {}", action.key, action.label));
            assert!(matches!(
                action.kind,
                RecoveryKind::Refresh | RecoveryKind::Retry | RecoveryKind::ClearFilters
            ));
        }
        assert_eq!(
            FirstVisitState::Unavailable.recovery().kind,
            RecoveryKind::Retry
        );
        assert_eq!(
            FirstVisitState::Filtered.recovery().kind,
            RecoveryKind::ClearFilters
        );
        assert_eq!(FirstVisitState::Filtered.recovery().key, 'a');
        assert_eq!(FirstVisitState::Empty.recovery().key, 'R');
    }

    #[test]
    fn classification_precedence_distinguishes_hidden_saved_stale_and_empty() {
        // Hidden loaded rows recover by clearing filters even in a saved view.
        let filtered = ContentFacts {
            saved_only: true,
            stale: true,
            filtered: true,
            loaded_rows: 3,
            visible_rows: 0,
            ..Default::default()
        };
        assert_eq!(
            FirstVisitState::classify(filtered),
            Some(FirstVisitState::Filtered)
        );
        // A hard read error stays unavailable with one retry action.
        let unavailable = ContentFacts {
            unavailable: true,
            saved_only: true,
            ..Default::default()
        };
        assert_eq!(
            FirstVisitState::classify(unavailable),
            Some(FirstVisitState::Unavailable)
        );
        // Saved-only wins over stale and empty; it never implies live source.
        let saved = ContentFacts {
            saved_only: true,
            stale: true,
            ..Default::default()
        };
        assert_eq!(
            FirstVisitState::classify(saved),
            Some(FirstVisitState::SavedOnly)
        );
        // Stale saved rows stay distinct from discovering and empty.
        let stale = ContentFacts {
            stale: true,
            discovering: true,
            loaded_rows: 1,
            visible_rows: 1,
            ..Default::default()
        };
        assert_eq!(
            FirstVisitState::classify(stale),
            Some(FirstVisitState::Stale)
        );
        // An in-flight first read is discovering, not empty.
        assert_eq!(
            FirstVisitState::classify(ContentFacts {
                reading: true,
                ..Default::default()
            }),
            Some(FirstVisitState::Discovering)
        );
        // Visible content itself is the useful result.
        assert_eq!(
            FirstVisitState::classify(ContentFacts {
                loaded_rows: 2,
                visible_rows: 2,
                ..Default::default()
            }),
            None
        );
        assert_eq!(
            FirstVisitState::classify(ContentFacts::default()),
            Some(FirstVisitState::Empty)
        );
    }

    #[test]
    fn fresh_home_shows_useful_status_before_optional_setup() {
        let mut visit = FirstVisit::with_first_launch(true, true);
        assert_eq!(visit.offer_state(), SetupOffer::WaitingForValue);
        assert!(!visit.offer_ready());
        assert!(!visit.take_offer(), "no setup before useful content");

        let state = visit.observe(facts_for(FirstVisitState::Discovering), None);
        assert_eq!(state, Some(FirstVisitState::Discovering));
        assert_eq!(
            visit.status_line().as_deref(),
            Some("Discovering sessions · R Refresh")
        );
        assert!(
            visit
                .detail_line()
                .unwrap()
                .contains("Saved history stays readable")
        );
        // The status exists, but setup is not ready until the useful frame is
        // actually presented.
        assert!(!visit.offer_ready());
        assert!(!visit.take_offer());

        visit.note_value_presented();
        assert!(visit.offer_ready());
        assert_eq!(visit.offer_state(), SetupOffer::Ready);
        assert!(visit.take_offer());
        assert_eq!(visit.offer_state(), SetupOffer::Requested);
        assert!(!visit.take_offer(), "only one optional offer per visit");
    }

    #[test]
    fn useful_rows_allow_setup_without_an_empty_or_error_state() {
        let mut visit = FirstVisit::new(true);
        let facts = ContentFacts {
            loaded_rows: 3,
            visible_rows: 3,
            ..Default::default()
        };
        assert_eq!(visit.observe(facts, None), None);
        assert_eq!(visit.status_line(), None);
        visit.note_value_presented();
        assert!(visit.offer_ready());
        assert!(visit.take_offer());
    }

    #[test]
    fn existing_preference_later_and_skip_suppress_the_optional_offer() {
        let mut remembered = FirstVisit::with_first_launch(true, false);
        assert_eq!(remembered.offer_state(), SetupOffer::Remembered);
        remembered.observe(facts_for(FirstVisitState::Empty), None);
        remembered.note_value_presented();
        assert!(!remembered.offer_ready());
        assert!(!remembered.take_offer());

        let mut unavailable = FirstVisit::new(false);
        assert_eq!(unavailable.offer_state(), SetupOffer::Unavailable);
        unavailable.note_value_presented();
        assert!(!unavailable.take_offer());

        let mut later = FirstVisit::new(true);
        later.observe(facts_for(FirstVisitState::Empty), None);
        later.note_value_presented();
        later.dismiss_later();
        assert_eq!(later.offer_state(), SetupOffer::Later);
        assert!(!later.take_offer());

        let mut skipped = FirstVisit::new(true);
        skipped.observe(facts_for(FirstVisitState::Empty), None);
        skipped.note_value_presented();
        skipped.mark_skipped();
        assert_eq!(skipped.offer_state(), SetupOffer::Skipped);
        assert!(!skipped.take_offer());

        let mut mark = FirstVisit::new(true);
        mark.mark_remembered();
        mark.note_value_presented();
        assert_eq!(mark.offer_state(), SetupOffer::Remembered);
        assert!(!mark.take_offer());
    }

    #[test]
    fn retry_diagnostics_and_no_source_states_never_request_setup() {
        // Unavailable with a diagnostic keeps one recovery action and does not
        // become a setup prompt or write anything.
        let mut unavailable = FirstVisit::new(true);
        let state = unavailable.observe(
            facts_for(FirstVisitState::Unavailable),
            Some("Collection unavailable: history.sqlite is read-only"),
        );
        assert_eq!(state, Some(FirstVisitState::Unavailable));
        assert_eq!(
            unavailable
                .recovery()
                .map(|action| (action.kind, action.key, action.label)),
            Some((RecoveryKind::Retry, 'R', "Retry"))
        );
        assert_eq!(
            unavailable.diagnostic(),
            Some("Collection unavailable: history.sqlite is read-only")
        );
        assert_eq!(unavailable.offer_state(), SetupOffer::WaitingForValue);
        assert!(!unavailable.take_offer());

        // Saved-only/no-source view stays useful with Refresh and no setup.
        let mut no_source = FirstVisit::new(true);
        no_source.observe(
            ContentFacts {
                saved_only: true,
                ..Default::default()
            },
            None,
        );
        assert_eq!(no_source.state(), Some(FirstVisitState::SavedOnly));
        assert_eq!(
            no_source
                .recovery()
                .map(|action| (action.kind, action.key, action.label)),
            Some((RecoveryKind::Refresh, 'R', "Refresh saved history"))
        );
        assert_eq!(no_source.offer_state(), SetupOffer::WaitingForValue);
    }

    #[test]
    fn diagnostic_copy_is_single_line_bounded_and_rendered_without_a_wall() {
        let mut visit = FirstVisit::new(true);
        let raw = format!("  first\nline\tsecond\u{7}\r\n{}", "x".repeat(300));
        visit.observe(facts_for(FirstVisitState::Unavailable), Some(&raw));
        let diagnostic = visit.diagnostic().expect("diagnostic retained");
        assert!(!diagnostic.chars().any(char::is_control));
        assert!(!diagnostic.contains('\n'));
        assert!(diagnostic.starts_with("first line second"));
        assert!(diagnostic.ends_with('…'));
        assert!(diagnostic.chars().count() <= MAX_DIAGNOSTIC_CHARS + 1);
        assert_eq!(
            visit.recovery().map(|action| action.kind),
            Some(RecoveryKind::Retry)
        );
        assert!(!visit.take_offer());

        let mut terminal = Terminal::new(TestBackend::new(72, 6)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                draw_status(frame, area, &visit);
            })
            .unwrap();
        let rendered = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>();
        assert!(
            rendered.contains("Session history unavailable"),
            "{rendered}"
        );
        assert!(rendered.contains("R Retry"), "{rendered}");
        assert!(
            rendered.contains("Diagnostic · first line second"),
            "{rendered}"
        );
        assert!(!rendered.contains("Enable local OpenTelemetry tracing"));
    }
}
