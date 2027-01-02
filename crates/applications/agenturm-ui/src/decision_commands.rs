//! Typed contextual commands shared by primary navigation, palette and help.
//!
//! Every key, label and detail is read from [`crate::keymap::ACTIONS`]. This
//! module never defines a second keyboard table: it classifies destinations
//! into the obvious primary path and the Inspect/palette depth, carries an
//! explicit unavailable reason instead of silently overriding a key, and names
//! the one failure route and the one chronological review route as typed
//! contracts.

// Typed palette/help helpers are exercised by the focused module tests and
// retained as the shared contract for contextual key wiring.
#![allow(dead_code)]

use crate::evidence_inbox::InboxActionKind;
use crate::keymap::{self, Action, Context, Destination};
use crate::palette;

/// Every destination known to the shell, in registry order.
pub(crate) const DESTINATIONS: &[Destination] = &[
    Destination::Home,
    Destination::Agents,
    Destination::Activity,
    Destination::Mcp,
    Destination::Traces,
    Destination::Host,
    Destination::Metrics,
    Destination::Findings,
    Destination::Operations,
    Destination::Usage,
];

/// Primary navigation stays directly visible at every supported size.
pub(crate) const PRIMARY_DESTINATIONS: &[Destination] = &[
    Destination::Home,
    Destination::Agents,
    Destination::Activity,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DestinationTier {
    Primary,
    Advanced,
}

pub(crate) fn destination_tier(destination: Destination) -> DestinationTier {
    if PRIMARY_DESTINATIONS.contains(&destination) {
        DestinationTier::Primary
    } else {
        DestinationTier::Advanced
    }
}

pub(crate) fn destination_action_id(destination: Destination) -> &'static str {
    match destination {
        Destination::Home => keymap::id::GO_HOME,
        Destination::Agents => keymap::id::GO_AGENTS,
        Destination::Activity => keymap::id::GO_ACTIVITY,
        Destination::Mcp => keymap::id::GO_MCP,
        Destination::Traces => keymap::id::GO_TRACES,
        Destination::Host => keymap::id::GO_HOST,
        Destination::Metrics => keymap::id::GO_METRICS,
        Destination::Findings => keymap::id::GO_FINDINGS,
        Destination::Operations => keymap::id::GO_OPERATIONS,
        Destination::Usage => keymap::id::GO_USAGE,
    }
}

pub(crate) fn destination_action(destination: Destination) -> Option<&'static Action> {
    keymap::find_action(destination_action_id(destination))
}

pub(crate) fn action_destination(action_id: &str) -> Option<Destination> {
    DESTINATIONS
        .iter()
        .copied()
        .find(|destination| destination_action_id(*destination) == action_id)
}

/// One canonical label for view bars, help and palette at every size.
pub(crate) fn destination_label(destination: Destination) -> &'static str {
    if destination == Destination::Home {
        return destination_action(destination).map_or("Home", |action| action.label);
    }
    keymap::NAVIGATION
        .iter()
        .chain(keymap::EXTRA_NAVIGATION)
        .find_map(|(_, candidate, label)| (*candidate == destination).then_some(*label))
        .unwrap_or("")
}

/// Existing numeric/single-key mapping. Home has no direct key and stays
/// reachable through the command palette.
pub(crate) fn destination_key(destination: Destination) -> Option<char> {
    keymap::NAVIGATION
        .iter()
        .chain(keymap::EXTRA_NAVIGATION)
        .find_map(|(key, candidate, _)| (*candidate == destination).then_some(*key))
}

/// Advanced destinations in registry order. Every one remains reachable from
/// the command palette and keeps its existing numeric/U mapping; the first
/// five also remain behind Inspect.
pub(crate) fn advanced_destinations() -> impl Iterator<Item = Destination> {
    DESTINATIONS
        .iter()
        .copied()
        .filter(|destination| destination_tier(*destination) == DestinationTier::Advanced)
}

/// One canonical failure route and one chronological review route.
///
/// Labels are single strings with no compact alias, so main/worker rows and
/// every terminal size advertise the same destination.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DecisionRoute {
    RecordedFailure,
    ChronologicalReview,
}

impl DecisionRoute {
    pub(crate) const ALL: [Self; 2] = [Self::RecordedFailure, Self::ChronologicalReview];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::RecordedFailure => keymap::RECORDED_FAILURES_LABEL,
            Self::ChronologicalReview => "Review the work",
        }
    }

    pub(crate) fn detail(self) -> &'static str {
        match self {
            Self::RecordedFailure => "Recorded failure evidence for the exact run or worker",
            Self::ChronologicalReview => {
                "Chronological checks, edits and outcomes for the exact run or turn"
            }
        }
    }

    pub(crate) fn action_id(self) -> &'static str {
        match self {
            Self::RecordedFailure => keymap::id::RECORDED_FAILURES,
            Self::ChronologicalReview => keymap::id::REVIEW,
        }
    }

    pub(crate) fn action(self) -> Option<&'static Action> {
        keymap::find_action(self.action_id())
    }

    pub(crate) fn help_line(self) -> String {
        let keys = self.action().map_or("", |action| action.keys);
        if keys.is_empty() {
            format!("{}  ·  {}", self.label(), self.detail())
        } else {
            format!("{:<14}{}  ·  {}", keys, self.label(), self.detail())
        }
    }

    /// The route an evidence-inbox action opens, if it is one of the two
    /// canonical decision routes.
    pub(crate) fn for_inbox_kind(kind: InboxActionKind) -> Option<Self> {
        match kind {
            InboxActionKind::InspectRecordedFailure => Some(Self::RecordedFailure),
            InboxActionKind::InspectReviewChronology => Some(Self::ChronologicalReview),
            _ => None,
        }
    }

    /// One stable inbox label per canonical route, independent of whether the
    /// row belongs to a worker or main session and independent of terminal
    /// size.
    pub(crate) fn inbox_label(kind: InboxActionKind) -> Option<&'static str> {
        Self::for_inbox_kind(kind).map(Self::label)
    }
}

/// Optional help section for the two canonical decision routes.
pub(crate) fn decision_routes_section() -> (&'static str, Vec<String>) {
    (
        "DECISION ROUTES",
        DecisionRoute::ALL
            .into_iter()
            .map(DecisionRoute::help_line)
            .collect(),
    )
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CommandState {
    Enabled,
    Disabled(&'static str),
    /// Explicitly not applicable in this state and intentionally omitted.
    Hidden,
}

impl CommandState {
    pub(crate) fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }

    pub(crate) fn reason(self) -> Option<&'static str> {
        match self {
            Self::Disabled(reason) => Some(reason),
            Self::Enabled | Self::Hidden => None,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ContextualCommand {
    action: &'static Action,
    state: CommandState,
}

impl ContextualCommand {
    pub(crate) fn id(&self) -> &'static str {
        self.action.id
    }

    pub(crate) fn keys(&self) -> &'static str {
        self.action.keys
    }

    pub(crate) fn label(&self) -> &'static str {
        self.action.label
    }

    pub(crate) fn detail(&self) -> &'static str {
        self.action.detail
    }

    pub(crate) fn group(&self) -> keymap::Group {
        self.action.group
    }

    pub(crate) fn enabled(&self) -> bool {
        self.state.is_enabled()
    }

    pub(crate) fn disabled_reason(&self) -> Option<&'static str> {
        self.state.reason()
    }

    pub(crate) fn help_line(&self) -> String {
        let base = if self.action.keys.is_empty() {
            format!("{}  ·  {}", self.label(), self.detail())
        } else {
            format!(
                "{:<14}{}  ·  {}",
                self.action.keys,
                self.label(),
                self.detail()
            )
        };
        match self.state {
            CommandState::Disabled(reason) => format!("{base}  ·  Unavailable · {reason}"),
            CommandState::Enabled | CommandState::Hidden => base,
        }
    }

    pub(crate) fn palette_entry_with_label(
        &self,
        label: impl Into<String>,
    ) -> Option<palette::Entry> {
        if self.action.id == keymap::id::PALETTE
            || keymap::PALETTE_EXCLUDED.contains(&self.action.id)
        {
            return None;
        }
        Some(match self.state {
            CommandState::Enabled => {
                palette::Entry::command(self.id(), label, self.detail(), self.action.group.label())
            }
            CommandState::Disabled(reason) => {
                palette::Entry::unavailable(self.id(), label, reason, self.action.group.label())
            }
            CommandState::Hidden => return None,
        })
    }
}

/// Contextual actions for one shell context, built from the existing keyboard
/// registry. `state` supplies the runtime availability (including a reason);
/// hidden actions must be requested explicitly.
pub(crate) struct CommandModel {
    commands: Vec<ContextualCommand>,
}

impl CommandModel {
    pub(crate) fn new(
        context: Context,
        mut state: impl FnMut(&'static str) -> CommandState,
    ) -> Self {
        let commands = keymap::actions(context)
            .filter_map(|action| {
                let state = state(action.id);
                (state != CommandState::Hidden).then_some(ContextualCommand { action, state })
            })
            .collect();
        Self { commands }
    }

    pub(crate) fn commands(&self) -> &[ContextualCommand] {
        &self.commands
    }

    pub(crate) fn find(&self, id: &str) -> Option<&ContextualCommand> {
        self.commands.iter().find(|command| command.id() == id)
    }

    /// Deterministic footer actions resolved from the same model. Disabled and
    /// hidden actions are never advertised as key hints.
    pub(crate) fn hints(&self, preferred: &[&str], limit: usize) -> Vec<String> {
        preferred
            .iter()
            .filter_map(|id| self.find(id))
            .filter(|command| command.enabled())
            .take(limit)
            .map(|command| {
                if command.keys().is_empty() {
                    command.label().to_owned()
                } else {
                    format!("{} {}", command.keys(), command.label())
                }
            })
            .collect()
    }

    pub(crate) fn palette_entries(
        &self,
        extra: impl IntoIterator<Item = palette::Entry>,
    ) -> Vec<palette::Entry> {
        self.palette_entries_with(|command| command.label().to_owned(), extra)
    }

    pub(crate) fn palette_entries_with(
        &self,
        mut label: impl FnMut(&ContextualCommand) -> String,
        extra: impl IntoIterator<Item = palette::Entry>,
    ) -> Vec<palette::Entry> {
        self.commands
            .iter()
            .filter_map(|command| command.palette_entry_with_label(label(command)))
            .chain(extra)
            .collect()
    }

    /// Contextual help advertises only actions that can actually run in this
    /// state. Unavailable actions keep their palette entry with the reason,
    /// while help avoids offering keys that would only explain a refusal.
    pub(crate) fn available_help_sections(&self) -> Vec<(&'static str, Vec<String>)> {
        let mut filtered = Vec::new();
        let mut sections: Vec<(&'static str, Vec<String>)> = Vec::new();
        for command in &self.commands {
            if !command.enabled() {
                continue;
            }
            filtered.push(ContextualCommand {
                action: command.action,
                state: CommandState::Enabled,
            });
        }
        let model = CommandModel { commands: filtered };
        sections.append(&mut model.help_sections());
        sections
    }

    /// Grouped reference with primary navigation first and advanced
    /// destinations last. Every action present in the model is emitted once
    /// (unless it was explicitly hidden), so search and the palette cannot
    /// orphan a shortcut behind a compact layout.
    pub(crate) fn help_sections(&self) -> Vec<(&'static str, Vec<String>)> {
        let mut primary = Vec::new();
        let mut advanced = Vec::new();
        let mut sections: Vec<(&'static str, Vec<String>)> = Vec::new();
        for command in &self.commands {
            if command.group() == keymap::Group::Navigate {
                match action_destination(command.id()) {
                    Some(destination) => match destination_tier(destination) {
                        DestinationTier::Primary => primary.push(command.help_line()),
                        DestinationTier::Advanced => advanced.push(command.help_line()),
                    },
                    None if command.id() == keymap::id::GO_INSPECT => {
                        primary.push(command.help_line());
                    }
                    None => advanced.push(command.help_line()),
                }
                continue;
            }
            let heading = command.group().label();
            match sections.iter_mut().find(|(group, _)| *group == heading) {
                Some((_, lines)) => lines.push(command.help_line()),
                None => sections.push((heading, vec![command.help_line()])),
            }
        }
        if !primary.is_empty() {
            sections.insert(0, ("NAVIGATION", primary));
        }
        if !advanced.is_empty() {
            sections.push(("ADVANCED DESTINATIONS", advanced));
        }
        sections
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::help::Help;
    use crate::palette::{Outcome, Palette};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::{Terminal, backend::TestBackend};

    const CONTEXTS: [Context; 10] = [
        Context::CommandCenter,
        Context::Overview,
        Context::Review,
        Context::Activity,
        Context::Changes,
        Context::Prompts,
        Context::Evidence,
        Context::Workbench,
        Context::Investigation,
        Context::Form,
    ];

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn enabled_model(context: Context) -> CommandModel {
        CommandModel::new(context, |_| CommandState::Enabled)
    }

    fn search(palette: &mut Palette, query: &str) {
        palette.key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
        for character in query.chars() {
            palette.key(key(KeyCode::Char(character)));
        }
    }

    #[test]
    fn primary_navigation_keeps_home_agents_and_work_log_obvious() {
        assert_eq!(
            PRIMARY_DESTINATIONS,
            &[
                Destination::Home,
                Destination::Agents,
                Destination::Activity
            ]
        );
        let labels: Vec<_> = PRIMARY_DESTINATIONS
            .iter()
            .map(|destination| destination_label(*destination))
            .collect();
        assert_eq!(labels, ["Home", "Agents", "Work log"]);
        assert_eq!(destination_key(Destination::Home), None);
        assert_eq!(destination_key(Destination::Agents), Some('1'));
        assert_eq!(destination_key(Destination::Activity), Some('2'));
        for destination in PRIMARY_DESTINATIONS {
            let action = destination_action(*destination)
                .unwrap_or_else(|| panic!("missing action for {destination:?}"));
            assert!(keymap::find_action(action.id).is_some());
            assert_eq!(destination_tier(*destination), DestinationTier::Primary);
        }
    }

    #[test]
    fn numeric_mappings_and_existing_shortcuts_are_not_overridden() {
        let expected = [
            ('1', Destination::Agents),
            ('2', Destination::Activity),
            ('3', Destination::Mcp),
            ('4', Destination::Traces),
            ('5', Destination::Host),
            ('6', Destination::Metrics),
            ('7', Destination::Findings),
            ('9', Destination::Operations),
            ('U', Destination::Usage),
        ];
        for (key, destination) in expected {
            assert_eq!(keymap::destination(KeyCode::Char(key)), Some(destination));
            assert_eq!(destination_key(destination), Some(key));
            let action = destination_action(destination).unwrap();
            assert!(
                action.keys.contains(key),
                "{} does not advertise its numeric mapping {key}",
                action.id
            );
        }
        let mut keys: Vec<char> = DESTINATIONS
            .iter()
            .filter_map(|destination| destination_key(*destination))
            .collect();
        let unique = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), unique, "destination keys must not collide");

        let inspect = keymap::find_action(keymap::id::GO_INSPECT).unwrap();
        assert!(inspect.keys.contains(keymap::INSPECT_PICKER_KEY));
        let failures = keymap::find_action(keymap::id::RECORDED_FAILURES).unwrap();
        assert!(failures.keys.contains(keymap::RECORDED_FAILURES_KEY));
        let palette = keymap::find_action(keymap::id::PALETTE).unwrap();
        assert!(palette.keys.contains("Ctrl+P"));
        assert!(palette.keys.contains(':'));
        assert!(keymap::palette(KeyEvent::new(
            KeyCode::Char('p'),
            KeyModifiers::CONTROL
        )));
        let help = keymap::find_action(keymap::id::HELP).unwrap();
        assert!(help.keys.contains("F1"));
        assert!(help.keys.contains('?'));
        assert!(keymap::is_help(KeyCode::F(1)));
        assert!(keymap::is_help(KeyCode::Char('?')));
        let review = keymap::find_action(keymap::id::REVIEW).unwrap();
        assert!(review.keys.contains("Ctrl+R"));
        assert!(review.keys.contains('V'));
        assert!(keymap::review(KeyEvent::new(
            KeyCode::Char('r'),
            KeyModifiers::CONTROL
        )));
    }

    #[test]
    fn every_advertised_action_comes_from_the_keyboard_registry() {
        for context in CONTEXTS {
            let model = enabled_model(context);
            let registry: Vec<_> = keymap::actions(context).collect();
            assert_eq!(model.commands().len(), registry.len());
            let mut ids = std::collections::BTreeSet::new();
            for (command, action) in model.commands().iter().zip(registry) {
                assert_eq!(command.id(), action.id);
                assert_eq!(command.keys(), action.keys);
                assert_eq!(command.label(), action.label);
                assert_eq!(command.detail(), action.detail);
                assert_eq!(command.group(), action.group);
                assert!(command.enabled());
                assert!(ids.insert(command.id()), "duplicate {}", command.id());
                assert_eq!(keymap::find_action(command.id()).unwrap().id, command.id());
            }
        }
    }

    #[test]
    fn disabled_reasons_are_advertised_and_hidden_actions_are_never_silent() {
        let hidden_id = keymap::id::TASK_DECISION_SUPERSEDE;
        let disabled_id = keymap::id::TASK_DECISION_ADD;
        let reason = "Open the task Decisions chooser first";
        let model = CommandModel::new(Context::Workbench, |id| {
            if id == hidden_id {
                CommandState::Hidden
            } else if id == disabled_id {
                CommandState::Disabled(reason)
            } else {
                CommandState::Enabled
            }
        });
        let disabled = model.find(disabled_id).unwrap();
        assert!(!disabled.enabled());
        assert_eq!(disabled.disabled_reason(), Some(reason));
        let line = disabled.help_line();
        assert!(line.contains("n"), "{line}");
        assert!(line.contains("Add decision"), "{line}");
        assert!(line.contains("Unavailable · "), "{line}");
        assert!(line.contains(reason), "{line}");
        assert!(
            !model
                .help_sections()
                .iter()
                .any(|(_, lines)| { lines.iter().any(|line| line.contains("Supersede decision")) }),
            "hidden action must not leak into help"
        );
        assert!(model.find(hidden_id).is_none());

        let entries = model.palette_entries(std::iter::empty());
        let entry = entries
            .iter()
            .find(|entry| entry.key == disabled_id)
            .unwrap();
        assert!(!entry.enabled);
        assert_eq!(entry.detail, reason);
        assert!(
            !entries.iter().any(|entry| entry.key == hidden_id),
            "hidden action must not leak into palette"
        );

        let mut palette = Palette::default();
        palette.open_commands(entries);
        // Before filtering, the unavailable action is visible and explains
        // why it cannot run. While filtering, unavailable actions are not
        // advertised as search results.
        assert!(
            palette
                .entries()
                .iter()
                .any(|entry| entry.key == disabled_id && !entry.enabled)
        );
        search(&mut palette, "add decision");
        assert!(
            palette
                .selected()
                .is_none_or(|entry| entry.enabled && entry.key != disabled_id)
        );
        match palette.key(key(KeyCode::Enter)) {
            Outcome::Run(chosen) => assert_ne!(chosen, disabled_id),
            Outcome::Open => {}
            other => panic!("unexpected filtered palette outcome: {other:?}"),
        }
        assert!(palette.is_open());
    }

    #[test]
    fn palette_discovers_primary_advanced_and_route_actions() {
        let entries = enabled_model(Context::CommandCenter).palette_entries(std::iter::empty());
        for (query, expected) in [
            ("home", keymap::id::GO_HOME),
            ("agents", keymap::id::GO_AGENTS),
            ("work log", keymap::id::GO_ACTIVITY),
            ("inspect destinations", keymap::id::GO_INSPECT),
            ("mcp", keymap::id::GO_MCP),
            ("traces", keymap::id::GO_TRACES),
            ("host", keymap::id::GO_HOST),
            ("metrics", keymap::id::GO_METRICS),
            ("recorded findings", keymap::id::GO_FINDINGS),
            ("operations", keymap::id::GO_OPERATIONS),
            ("usage", keymap::id::GO_USAGE),
            ("recorded failures", keymap::id::RECORDED_FAILURES),
            ("review recorded work", keymap::id::REVIEW),
        ] {
            let mut palette = Palette::default();
            palette.open_commands(entries.clone());
            search(&mut palette, query);
            assert_eq!(
                palette.selected().map(|entry| entry.key.as_str()),
                Some(expected),
                "query {query:?} must discover {expected}"
            );
            assert_eq!(
                palette.key(key(KeyCode::Enter)),
                Outcome::Run(expected.into())
            );
        }
    }

    #[test]
    fn advanced_destinations_stay_reachable_without_cluttering_primary_nav() {
        let model = enabled_model(Context::CommandCenter);
        let sections = model.help_sections();
        let primary = sections
            .iter()
            .find(|(heading, _)| *heading == "NAVIGATION")
            .unwrap();
        for id in [
            keymap::id::GO_HOME,
            keymap::id::GO_AGENTS,
            keymap::id::GO_ACTIVITY,
            keymap::id::GO_INSPECT,
        ] {
            let action = keymap::find_action(id).unwrap();
            assert!(
                primary.1.iter().any(|line| line.contains(action.label)),
                "primary navigation is missing {}: {:?}",
                action.label,
                primary.1
            );
        }
        let advanced = sections
            .iter()
            .find(|(heading, _)| *heading == "ADVANCED DESTINATIONS")
            .unwrap();
        assert_eq!(advanced.0, sections.last().unwrap().0);
        for (key, destination) in [
            ('3', Destination::Mcp),
            ('4', Destination::Traces),
            ('5', Destination::Host),
            ('6', Destination::Metrics),
            ('7', Destination::Findings),
            ('9', Destination::Operations),
            ('U', Destination::Usage),
        ] {
            assert_eq!(destination_tier(destination), DestinationTier::Advanced);
            let action = destination_action(destination).unwrap();
            assert!(
                advanced.1.iter().any(|line| line.contains(action.label)),
                "advanced destinations must keep {} ({key})",
                action.label
            );
            assert!(
                model
                    .palette_entries(std::iter::empty())
                    .iter()
                    .any(|entry| {
                        entry.key == destination_action_id(destination) && entry.enabled
                    }),
                "advanced destination {destination:?} must stay discoverable in the palette"
            );
        }
        assert_eq!(advanced_destinations().count(), 7);
        // Every non-primary destination is accounted for once.
        let total: usize = sections.iter().map(|(_, lines)| lines.len()).sum();
        assert_eq!(total, model.commands().len());
    }

    #[test]
    fn canonical_failure_and_chronological_review_routes_have_one_label() {
        assert_eq!(
            DecisionRoute::ALL,
            [
                DecisionRoute::RecordedFailure,
                DecisionRoute::ChronologicalReview
            ]
        );
        assert_eq!(
            DecisionRoute::RecordedFailure.label(),
            keymap::RECORDED_FAILURES_LABEL
        );
        assert_eq!(
            DecisionRoute::ChronologicalReview.label(),
            "Review the work"
        );
        assert_eq!(
            DecisionRoute::RecordedFailure.action_id(),
            keymap::id::RECORDED_FAILURES
        );
        assert_eq!(
            DecisionRoute::ChronologicalReview.action_id(),
            keymap::id::REVIEW
        );
        for route in DecisionRoute::ALL {
            let action = route.action().unwrap();
            assert!(action.id == route.action_id());
            assert!(!route.detail().is_empty());
            assert!(route.help_line().contains(route.label()));
            assert_eq!(route.label(), route.label());
        }
        assert_eq!(
            DecisionRoute::inbox_label(InboxActionKind::InspectRecordedFailure),
            Some(keymap::RECORDED_FAILURES_LABEL)
        );
        assert_eq!(
            DecisionRoute::inbox_label(InboxActionKind::InspectReviewChronology),
            Some("Review the work")
        );
        assert_eq!(
            DecisionRoute::for_inbox_kind(InboxActionKind::InspectRecordedFailure),
            Some(DecisionRoute::RecordedFailure)
        );
        assert_eq!(
            DecisionRoute::for_inbox_kind(InboxActionKind::InspectReviewChronology),
            Some(DecisionRoute::ChronologicalReview)
        );
        assert_eq!(
            DecisionRoute::for_inbox_kind(InboxActionKind::InspectRequest),
            None
        );
        assert_eq!(
            DecisionRoute::inbox_label(InboxActionKind::InspectRequest),
            None
        );
        let section = decision_routes_section();
        assert_eq!(section.0, "DECISION ROUTES");
        assert_eq!(section.1.len(), 2);
        for route in DecisionRoute::ALL {
            assert!(
                section.1.iter().any(|line| line.contains(route.label())),
                "missing route label {}",
                route.label()
            );
        }
    }

    #[test]
    fn help_renders_primary_navigation_and_canonical_routes_at_each_size() {
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let model = enabled_model(Context::CommandCenter);
            let mut sections = model.help_sections();
            let navigation = sections.remove(0);
            assert_eq!(navigation.0, "NAVIGATION");
            let mut help = Help::default();
            help.open(
                "Command center",
                vec![decision_routes_section(), navigation],
            );
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|frame| help.draw(frame)).unwrap();
            let rendered: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            for expected in [
                "NAVIGATION",
                "Home",
                "All agents",
                "Work log",
                "DECISION ROUTES",
                "Recorded failures",
                "Review the work",
            ] {
                assert!(
                    rendered.contains(expected),
                    "{width}×{height} missing {expected}: {rendered}"
                );
            }
        }
    }

    #[test]
    fn hints_only_advertise_enabled_context_actions() {
        let model = CommandModel::new(Context::CommandCenter, |id| {
            if id == keymap::id::GO_AGENTS {
                CommandState::Disabled("No session page is loaded")
            } else {
                CommandState::Enabled
            }
        });
        let hints = model.hints(&[keymap::id::GO_AGENTS, keymap::id::GO_ACTIVITY], 3);
        assert_eq!(hints, ["2 Work log"]);
        let unknown = model.hints(&["not-an-action"], 3);
        assert!(unknown.is_empty());
    }
}
