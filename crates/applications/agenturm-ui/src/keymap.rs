//! One action inventory for cockpit key dispatch, footer hints and `F1` help.
//!
//! The shell never hard-codes a provider. It names a destination or an action
//! and lets the per-view modules interpret it. Text editors and private modals
//! own their input: see [`Focus`] and [`text_entry`] for the ownership rules.
//!
//! Every action row carries its real key bindings. Dispatch, contextual help,
//! footer hints and the command palette resolve the same row, and
//! `action_unavailable` supplies the runtime reason when a key cannot act.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Destination {
    Home,
    Agents,
    Activity,
    Mcp,
    Traces,
    Host,
    Metrics,
    Findings,
    Operations,
    Usage,
}

/// The seven Python 0.2.8 root destinations. `1`..`7` never move.
pub(crate) const NAVIGATION: &[(char, Destination, &str)] = &[
    ('1', Destination::Agents, "Agents"),
    ('2', Destination::Activity, "Work log"),
    ('3', Destination::Mcp, "MCP"),
    ('4', Destination::Traces, "Traces"),
    ('5', Destination::Host, "Host"),
    ('6', Destination::Metrics, "Metrics"),
    ('7', Destination::Findings, "Findings"),
];

/// Unoccupied action key for the primary Inspect picker. Lowercase `i` stays
/// owned by the MCP operation inventory; numeric 1..7 stay on their views.
pub(crate) const INSPECT_PICKER_KEY: char = 'I';
pub(crate) const RECORDED_FAILURES_KEY: char = 'N';
pub(crate) const RECORDED_FAILURES_LABEL: &str = "Recorded failures";
pub(crate) const FAILED_RUNS_LABEL: &str = "Failed/interrupted runs";

/// Rust-only destinations. They stay outside `1`..`7` so the reference root
/// destinations remain recognizable, and are exposed through help and the
/// command palette even when the terminal clips the numbered strip.
pub(crate) const EXTRA_NAVIGATION: &[(char, Destination, &str)] = &[
    ('9', Destination::Operations, "Operations"),
    ('U', Destination::Usage, "Usage"),
];

pub(crate) fn destination(code: KeyCode) -> Option<Destination> {
    let KeyCode::Char(character) = code else {
        return None;
    };
    NAVIGATION
        .iter()
        .chain(EXTRA_NAVIGATION)
        .find_map(|(key, dest, _)| (*key == character).then_some(*dest))
}

/// Stable action identifiers shared by dispatch, footers, help and the palette.
pub(crate) mod id {
    pub(crate) const GO_HOME: &str = "go.home";
    pub(crate) const GO_AGENTS: &str = "go.agents";
    pub(crate) const GO_ACTIVITY: &str = "go.activity";
    pub(crate) const GO_INSPECT: &str = "go.inspect";
    pub(crate) const GO_MCP: &str = "go.mcp";
    pub(crate) const GO_TRACES: &str = "go.traces";
    pub(crate) const GO_HOST: &str = "go.host";
    pub(crate) const GO_METRICS: &str = "go.metrics";
    pub(crate) const GO_FINDINGS: &str = "go.findings";
    pub(crate) const GO_OPERATIONS: &str = "go.operations";
    pub(crate) const GO_USAGE: &str = "go.usage";
    pub(crate) const PALETTE: &str = "cockpit.palette";
    pub(crate) const THEMES: &str = "cockpit.themes";
    pub(crate) const HELP: &str = "cockpit.help";
    pub(crate) const SESSION_CHOOSER: &str = "session.choose";
    pub(crate) const SCOPE_TODAY: &str = "session.today";
    pub(crate) const SCOPE_HISTORY: &str = "session.history";
    pub(crate) const FAILED_RUNS: &str = "session.failed-runs";
    pub(crate) const SESSION_SUBTREE: &str = "evidence.scope.subtree";
    pub(crate) const SCOPE_SELECTED: &str = "evidence.scope.session";
    pub(crate) const SCOPE_ALL: &str = "evidence.scope.all";
    pub(crate) const LIVE_PAUSE: &str = "live.pause";
    pub(crate) const LIVE_REFRESH: &str = "live.refresh";
    pub(crate) const DIAGNOSTICS: &str = "diagnostics.open";
    pub(crate) const RETRY_CONNECTION: &str = "diagnostics.retry";
    pub(crate) const HISTORY_PATHS: &str = "history.paths";
    pub(crate) const HISTORY_COMMANDS: &str = "history.commands";
    pub(crate) const HISTORY_INSTRUCTIONS: &str = "history.instructions";
    pub(crate) const HISTORY_FAILURES: &str = "history.failures";
    pub(crate) const RECORDED_FAILURES: &str = "session.recorded-failures";
    pub(crate) const HISTORY_FAILED_COMMAND: &str = "history.failed-command";
    pub(crate) const REVIEW: &str = "view.review";
    pub(crate) const PROMPTS: &str = "view.prompts";
    pub(crate) const REPLY: &str = "view.reply";
    pub(crate) const TRACES: &str = "view.traces";
    pub(crate) const OLDER_PAGE: &str = "view.older-page";
    pub(crate) const NEWER_PAGE: &str = "view.newer-page";
    pub(crate) const LATEST_PAGE: &str = "view.latest-page";
    pub(crate) const TURN: &str = "view.turn";
    pub(crate) const MCP_PAYLOAD: &str = "view.mcp-payload";
    pub(crate) const FILE_EDITS: &str = "view.file-edits";
    pub(crate) const COMMAND_PAYLOAD: &str = "view.command-payload";
    pub(crate) const REVIEW_NOTES: &str = "view.review-notes";
    pub(crate) const MARK_REVIEWED: &str = "view.mark-reviewed";
    pub(crate) const COPY: &str = "view.copy";
    pub(crate) const EXPORT: &str = "view.export";
    pub(crate) const REVIEW_REFRESH: &str = "review.refresh";
    pub(crate) const REVIEW_CONTROLS: &str = "review.controls";
    pub(crate) const REVIEW_SAVE_TASK: &str = "review.save-task";
    pub(crate) const REVIEW_EXCERPT: &str = "review.excerpt";
    pub(crate) const REVIEW_DRAFT: &str = "review.draft";
    pub(crate) const REVIEW_GIT: &str = "review.git";
    pub(crate) const REVIEW_MAP: &str = "review.map";
    pub(crate) const INTERNAL_REVIEWS: &str = "view.internal-reviews";
    pub(crate) const WORKFLOW: &str = "view.workflow";
    pub(crate) const WORKFLOW_INCIDENTS: &str = "workflow.incidents";
    pub(crate) const WORKFLOW_SEEN: &str = "workflow.seen";
    pub(crate) const WORKFLOW_LOCATE: &str = "workflow.locate";
    pub(crate) const ROSTER_LOCATE: &str = "session.locate-request";
    pub(crate) const WORKFLOW_RESUME: &str = "workflow.resume";
    pub(crate) const WORKFLOW_RETRY: &str = "workflow.retry";
    pub(crate) const WORKFLOW_SETTINGS: &str = "workflow.settings";
    pub(crate) const STORAGE_SETTINGS: &str = "settings.storage";
    pub(crate) const TASKS: &str = "view.tasks";
    pub(crate) const TASK_SEARCH: &str = "task.search";
    pub(crate) const TASK_BRIEF: &str = "task.brief";
    pub(crate) const TASK_DECISIONS: &str = "task.decisions";
    pub(crate) const TASK_DECISION_ADD: &str = "task.decision-add";
    pub(crate) const TASK_DECISION_SUPERSEDE: &str = "task.decision-supersede";
    pub(crate) const HANDOFF_PREVIEW: &str = "handoff.preview";
    pub(crate) const HANDOFF_COPY: &str = "handoff.copy";
    pub(crate) const EVIDENCE_FILTER: &str = "evidence.filter";
    pub(crate) const ACTIVITY_REQUESTS: &str = "activity.prompts-only";
    pub(crate) const WORK_LOG_KIND: &str = "worklog.kind-filter";
    pub(crate) const WORK_LOG_REFERENCES: &str = "worklog.references";
    pub(crate) const WORK_LOG_WORKER: &str = "worklog.worker";
    pub(crate) const EVIDENCE_HOME_END: &str = "evidence.home-end";
    pub(crate) const EVIDENCE_PAGE: &str = "evidence.page";
    pub(crate) const PROMPT_READ: &str = "prompt.read";
    pub(crate) const PROMPT_OLDER: &str = "prompt.older";
    pub(crate) const PROMPT_NEWER: &str = "prompt.newer";
    pub(crate) const PROMPT_LATEST: &str = "prompt.latest";
    pub(crate) const PROMPT_PRESENTATION: &str = "prompt.presentation";
    pub(crate) const PROMPT_BACK: &str = "prompt.back";
    pub(crate) const PROMPT_MAIN_SESSION: &str = "prompt.main-session";
    pub(crate) const PROMPT_EARLIER_PAGE: &str = "prompt.earlier-page";
    pub(crate) const PROMPT_RETRY: &str = "prompt.retry";
    pub(crate) const ATTENTION: &str = "session.attention";
    pub(crate) const MARK_SEEN: &str = "session.mark-seen";
    pub(crate) const REVIEW_FILTER: &str = "session.review-filter";
    pub(crate) const GROUP: &str = "session.group";
    pub(crate) const TREE: &str = "session.tree";
    pub(crate) const RESET: &str = "session.reset";
    pub(crate) const FAMILY: &str = "session.family";
    pub(crate) const OVERVIEW: &str = "session.overview";
    pub(crate) const SESSION_ACTIVITY: &str = "session.activity";
    pub(crate) const SESSION_CHANGES: &str = "session.changes";
    pub(crate) const SESSION_PERMISSIONS: &str = "session.permissions";
    pub(crate) const SESSION_USAGE: &str = "session.usage";
    pub(crate) const SESSION_METRICS: &str = "session.metrics";
    pub(crate) const HOST_NOW: &str = "host.now";
    pub(crate) const INSPECTOR_MODE: &str = "session.inspector-mode";
    pub(crate) const INSPECTOR_SECTIONS: &str = "session.sections";
    pub(crate) const SEARCH: &str = "view.search";
    pub(crate) const INSPECT: &str = "view.inspect";
    pub(crate) const BACK: &str = "view.back";
    pub(crate) const MANAGE_REPLY_ACCESS: &str = "reply.access";
    pub(crate) const MOVE: &str = "view.move";
    pub(crate) const QUIT: &str = "cockpit.quit";
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Group {
    Navigate,
    Session,
    Evidence,
    Live,
    Search,
    Page,
    Review,
    Workflow,
    Settings,
    System,
}

impl Group {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Navigate => "VIEWS",
            Self::Session => "SESSION",
            Self::Evidence => "EVIDENCE",
            Self::Live => "LIVE AND DIAGNOSTICS",
            Self::Search => "SEARCH",
            Self::Page => "PAGES AND SELECTION",
            Self::Review => "REVIEW AND PROMPTS",
            Self::Workflow => "WORKFLOW AND SAVED WORK",
            Self::Settings => "SETTINGS",
            Self::System => "SYSTEM",
        }
    }
}

/// Runtime keyboard ownership context. Each context has its own primary keys
/// and contextual help; global navigation and help remain available.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Context {
    CommandCenter,
    Overview,
    Review,
    Activity,
    Changes,
    Prompts,
    Evidence,
    Workbench,
    Investigation,
    Form,
}

impl Context {
    #[allow(dead_code)] // exercised by the keyboard/help tests
    pub(crate) const fn every() -> &'static [Context] {
        &[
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
        ]
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::CommandCenter => "Command center",
            Self::Overview => "Session overview",
            Self::Review => "Session review",
            Self::Activity => "Activity",
            Self::Changes => "Changes",
            Self::Prompts => "Prompts",
            Self::Evidence => "Session history and inspector",
            Self::Workbench => "Workbench",
            Self::Investigation => "Retained history investigation",
            Self::Form => "Export form",
        }
    }
}

const ALL_CONTEXTS: &[Context] = &[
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
const SESSION_CONTEXTS: &[Context] = &[
    Context::CommandCenter,
    Context::Overview,
    Context::Review,
    Context::Activity,
    Context::Changes,
    Context::Evidence,
];
const SEARCH_CONTEXTS: &[Context] = &[
    Context::CommandCenter,
    Context::Review,
    Context::Activity,
    Context::Changes,
    Context::Evidence,
    Context::Prompts,
];
const EVIDENCE_CONTEXTS: &[Context] = &[
    Context::Activity,
    Context::Changes,
    Context::Review,
    Context::Evidence,
];
const BACK_CONTEXTS: &[Context] = &[
    Context::CommandCenter,
    Context::Overview,
    Context::Review,
    Context::Activity,
    Context::Changes,
    Context::Evidence,
    Context::Workbench,
    Context::Investigation,
    Context::Form,
];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KeyPattern {
    Plain(KeyCode),
    Ctrl(char),
    Alt(KeyCode),
}

impl KeyPattern {
    fn matches(self, key: KeyEvent) -> bool {
        match self {
            Self::Plain(code) => {
                if matches!(code, KeyCode::BackTab) {
                    return key.code == KeyCode::BackTab
                        || (key.code == KeyCode::Tab
                            && key.modifiers.contains(KeyModifiers::SHIFT));
                }
                if matches!(code, KeyCode::Tab) {
                    return key.code == KeyCode::Tab
                        && !key.modifiers.contains(KeyModifiers::SHIFT);
                }
                plain(key) == Some(code)
            }
            Self::Ctrl(expected) => {
                key.modifiers == KeyModifiers::CONTROL
                    && matches!(key.code, KeyCode::Char(c) if c.eq_ignore_ascii_case(&expected))
            }
            Self::Alt(code) => key.modifiers == KeyModifiers::ALT && key.code == code,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Binding {
    pub(crate) key: KeyPattern,
    pub(crate) label: &'static str,
    /// Legacy aliases remain reachable but are never advertised or resolved
    /// as the primary shortcut when a context has a conflicting primary.
    pub(crate) advertised: bool,
}

pub(crate) const fn b_plain(code: KeyCode, label: &'static str) -> Binding {
    Binding {
        key: KeyPattern::Plain(code),
        label,
        advertised: true,
    }
}

pub(crate) const fn b_char(ch: char, label: &'static str) -> Binding {
    b_plain(KeyCode::Char(ch), label)
}

pub(crate) const fn b_code(code: KeyCode, label: &'static str) -> Binding {
    b_plain(code, label)
}

pub(crate) const fn b_ctrl(ch: char, label: &'static str) -> Binding {
    Binding {
        key: KeyPattern::Ctrl(ch),
        label,
        advertised: true,
    }
}

pub(crate) const fn b_alt(code: KeyCode, label: &'static str) -> Binding {
    Binding {
        key: KeyPattern::Alt(code),
        label,
        advertised: true,
    }
}

pub(crate) const fn legacy(binding: Binding) -> Binding {
    Binding {
        advertised: false,
        ..binding
    }
}

pub(crate) struct Action {
    pub(crate) id: &'static str,
    pub(crate) keys: &'static str,
    pub(crate) bindings: &'static [Binding],
    pub(crate) label: &'static str,
    pub(crate) detail: &'static str,
    pub(crate) group: Group,
    pub(crate) contexts: &'static [Context],
}

const fn action(
    id: &'static str,
    keys: &'static str,
    bindings: &'static [Binding],
    label: &'static str,
    detail: &'static str,
    group: Group,
    contexts: &'static [Context],
) -> Action {
    Action {
        id,
        keys,
        bindings,
        label,
        detail,
        group,
        contexts,
    }
}

/// Complete keyboard inventory. Dispatch, footers, help and the palette all
/// read this table; each action's bindings are its actual shell keys.
pub(crate) const ACTIONS: &[Action] = &[
    action(
        id::GO_HOME,
        "palette",
        &[],
        "Home",
        "Open requests, recent results and recorded work",
        Group::Navigate,
        ALL_CONTEXTS,
    ),
    action(
        id::GO_AGENTS,
        "1",
        &[b_char('1', "1")],
        "All agents",
        "Return to the command center and the named session roster",
        Group::Navigate,
        ALL_CONTEXTS,
    ),
    action(
        id::GO_ACTIVITY,
        "2",
        &[b_char('2', "2")],
        "Work log",
        "Developer work log across authorized sources. For one exact agent, choose Work log in its inspector",
        Group::Navigate,
        ALL_CONTEXTS,
    ),
    action(
        id::GO_INSPECT,
        "I",
        &[b_char('I', "I")],
        "Inspect destinations",
        "Open the one Inspect picker for secondary destinations; type to filter, Tab/Shift+Tab focus, Enter opens",
        Group::Navigate,
        ALL_CONTEXTS,
    ),
    action(
        id::GO_MCP,
        "3",
        &[b_char('3', "3")],
        "MCP",
        "MCP calls across authorized sources. For one session, choose MCP in its inspector",
        Group::Navigate,
        ALL_CONTEXTS,
    ),
    action(
        id::GO_TRACES,
        "4",
        &[b_char('4', "4")],
        "Traces",
        "Recorded execution traces",
        Group::Navigate,
        ALL_CONTEXTS,
    ),
    action(
        id::GO_HOST,
        "5",
        &[b_char('5', "5")],
        "Host",
        "Current or recorded host evidence",
        Group::Navigate,
        ALL_CONTEXTS,
    ),
    action(
        id::GO_METRICS,
        "6",
        &[b_char('6', "6")],
        "Metrics",
        "Retained metric instruments",
        Group::Navigate,
        ALL_CONTEXTS,
    ),
    action(
        id::GO_FINDINGS,
        "7",
        &[b_char('7', "7")],
        "Recorded findings",
        "Grouped recorded failure metadata across authorized sources; not collection health",
        Group::Navigate,
        ALL_CONTEXTS,
    ),
    action(
        id::GO_OPERATIONS,
        "9",
        &[b_char('9', "9")],
        "Operations (Rust)",
        "Rust-only retained operation evidence",
        Group::Navigate,
        ALL_CONTEXTS,
    ),
    action(
        id::GO_USAGE,
        "U",
        &[b_char('U', "U")],
        "Usage (Rust)",
        "Rust-only combined retained usage",
        Group::Navigate,
        ALL_CONTEXTS,
    ),
    action(
        id::PALETTE,
        "Ctrl+P / :",
        &[b_ctrl('p', "Ctrl+P"), b_char(':', ":")],
        "Command palette",
        "Search destinations, sessions, scopes, live controls and current-view actions",
        Group::System,
        ALL_CONTEXTS,
    ),
    action(
        id::THEMES,
        "F2",
        &[b_code(KeyCode::F(2), "F2")],
        "Themes",
        "Preview and apply Observation, Current, Bright, Dark or Solarized",
        Group::System,
        ALL_CONTEXTS,
    ),
    action(
        id::HELP,
        "F1 / ?",
        &[b_char('?', "?"), b_code(KeyCode::F(1), "F1")],
        "Contextual help",
        "Scrollable reference for this cockpit context; returns to the same control",
        Group::System,
        ALL_CONTEXTS,
    ),
    action(
        id::SESSION_CHOOSER,
        "",
        &[],
        "Choose agent session",
        "Choose an exact owner from the loaded page and show it in Agents; keep other roster filters",
        Group::Session,
        &[Context::CommandCenter],
    ),
    action(
        id::SCOPE_TODAY,
        "T",
        &[b_char('T', "T")],
        "Show Today",
        "Sessions updated on the current local calendar date, reviewed or not",
        Group::Session,
        &[Context::CommandCenter],
    ),
    action(
        id::SCOPE_HISTORY,
        "O",
        &[b_char('O', "O")],
        "Show History",
        "Remove only the time limit; keep other filters on this page",
        Group::Session,
        &[Context::CommandCenter],
    ),
    action(
        id::FAILED_RUNS,
        "E",
        &[b_char('E', "E")],
        FAILED_RUNS_LABEL,
        "Filter the loaded roster by failed or interrupted lifecycle or a worker failure",
        Group::Session,
        &[Context::CommandCenter],
    ),
    action(
        id::SESSION_SUBTREE,
        "S",
        &[b_char('S', "S")],
        "Evidence subtree scope",
        "Add confirmed delegated descendants to the selected agent scope",
        Group::Evidence,
        &[Context::CommandCenter],
    ),
    action(
        id::SCOPE_SELECTED,
        "",
        &[],
        "Scope evidence to this session",
        "Open Activity for the exact selected session or turn",
        Group::Evidence,
        SESSION_CONTEXTS,
    ),
    action(
        id::SCOPE_ALL,
        "",
        &[],
        "Clear evidence scope",
        "Return related evidence to all authorized sources",
        Group::Evidence,
        SESSION_CONTEXTS,
    ),
    action(
        id::LIVE_PAUSE,
        "p",
        &[b_char('p', "p")],
        "Pause or resume live updates",
        "Collection continues while the display is frozen",
        Group::Live,
        &[
            Context::CommandCenter,
            Context::Overview,
            Context::Review,
            Context::Activity,
            Context::Changes,
            Context::Evidence,
        ],
    ),
    action(
        id::LIVE_REFRESH,
        "R",
        &[b_char('R', "R")],
        "Refresh now",
        "Re-read the current scope without waiting for the next poll",
        Group::Live,
        &[
            Context::CommandCenter,
            Context::Overview,
            Context::Activity,
            Context::Changes,
            Context::Evidence,
        ],
    ),
    action(
        id::DIAGNOSTICS,
        "d",
        &[b_char('d', "d")],
        "Collection diagnostics",
        "Source read errors, saved-history state, freshness/coverage and recent backfill limits",
        Group::Live,
        &[
            Context::CommandCenter,
            Context::Overview,
            Context::Review,
            Context::Activity,
            Context::Changes,
        ],
    ),
    action(
        id::RETRY_CONNECTION,
        "",
        &[],
        "Retry connection now",
        "Retry the current reader; unavailable data stays explicitly empty",
        Group::Live,
        SESSION_CONTEXTS,
    ),
    action(
        id::HISTORY_PATHS,
        "",
        &[],
        "Investigate recorded paths",
        "Search exact recorded paths in the retained scope",
        Group::Search,
        SESSION_CONTEXTS,
    ),
    action(
        id::HISTORY_COMMANDS,
        "",
        &[],
        "Investigate commands",
        "Search literal recorded command phrases",
        Group::Search,
        SESSION_CONTEXTS,
    ),
    action(
        id::HISTORY_INSTRUCTIONS,
        "",
        &[],
        "Investigate instructions",
        "Search literal recorded user instructions",
        Group::Search,
        SESSION_CONTEXTS,
    ),
    action(
        id::HISTORY_FAILURES,
        "Ctrl+F",
        &[b_ctrl('f', "Ctrl+F")],
        "Investigate failures",
        "Reported lifecycle, tool, MCP, check, trace and log failures",
        Group::Search,
        SESSION_CONTEXTS,
    ),
    action(
        id::HISTORY_FAILED_COMMAND,
        "",
        &[],
        "Investigate failed commands",
        "Literal source-confirmed failed command phrases",
        Group::Search,
        SESSION_CONTEXTS,
    ),
    action(
        id::SEARCH,
        "/",
        &[b_char('/', "/")],
        "Search this view",
        "Filter the visible page; Esc returns to the list",
        Group::Search,
        SEARCH_CONTEXTS,
    ),
    action(
        id::EVIDENCE_FILTER,
        "/ filter · Esc clear",
        &[],
        "Evidence page filter",
        "Apply every query word to the selected evidence table; the committed filter follows older and newer pages",
        Group::Search,
        EVIDENCE_CONTEXTS,
    ),
    action(
        id::ACTIVITY_REQUESTS,
        "F",
        &[b_char('F', "F")],
        "Agent requests only",
        "Show recorded agent requests (approval or user input), not user-authored chat prompts; F restores all activity",
        Group::Search,
        &[Context::Activity, Context::Changes, Context::Evidence],
    ),
    action(
        id::WORK_LOG_KIND,
        "f",
        &[b_char('f', "f")],
        "Work log kind filter",
        "Cycle All, Files, Commands, Checks, MCP and Errors over the loaded work-log actions; the agent scope does not change",
        Group::Search,
        &[Context::Activity],
    ),
    action(
        id::WORK_LOG_REFERENCES,
        "#",
        &[b_char('#', "#")],
        "References",
        "Show or hide technical source, session, trace, turn, event and revision references for the selected evidence row",
        Group::Evidence,
        EVIDENCE_CONTEXTS,
    ),
    action(
        id::WORK_LOG_WORKER,
        "W",
        &[b_char('W', "W")],
        "Work log worker",
        "Cycle all loaded workers, main agent only, then each worker derived from the loaded page; partial pages may miss earlier workers",
        Group::Evidence,
        &[Context::Activity],
    ),
    action(
        id::EVIDENCE_HOME_END,
        "Home / End",
        &[b_code(KeyCode::Home, "Home"), b_code(KeyCode::End, "End")],
        "Evidence first or last",
        "Select the first or last catalog series, point or visible evidence row",
        Group::Page,
        EVIDENCE_CONTEXTS,
    ),
    action(
        id::EVIDENCE_PAGE,
        "PgUp / PgDn",
        &[
            b_code(KeyCode::PageUp, "PgUp"),
            b_code(KeyCode::PageDown, "PgDn"),
        ],
        "Evidence page or detail scroll",
        "Scroll the selected detail by one page, or step the retained investigation page stack",
        Group::Page,
        &[
            Context::Activity,
            Context::Changes,
            Context::Review,
            Context::Evidence,
            Context::Investigation,
        ],
    ),
    action(
        id::REVIEW,
        "Ctrl+R / V",
        &[b_ctrl('r', "Ctrl+R"), b_char('V', "V")],
        "Review recorded work",
        "Open exact scoped checks, edits and errors",
        Group::Review,
        SESSION_CONTEXTS,
    ),
    action(
        id::PROMPTS,
        "P",
        &[b_char('P', "P")],
        "Prompt history",
        "Read recorded requests for the selected session",
        Group::Review,
        SESSION_CONTEXTS,
    ),
    action(
        id::MANAGE_REPLY_ACCESS,
        "a",
        &[b_char('a', "a")],
        "Manage reply access",
        "Review or change the separate assistant reply permission for this exact source",
        Group::Review,
        &[Context::Overview],
    ),
    action(
        id::REPLY,
        "r",
        &[b_char('r', "r")],
        "Read agent reply",
        "Expand the separately authorized visible agent reply for the selected Overview session; Esc returns to the same session",
        Group::Review,
        &[Context::Overview],
    ),
    action(
        id::RECORDED_FAILURES,
        "N",
        &[b_char('N', "N")],
        RECORDED_FAILURES_LABEL,
        "N · Search retained failure metadata for the exact selected Agents row at its snapshot",
        Group::Evidence,
        &[Context::CommandCenter],
    ),
    action(
        id::PROMPT_READ,
        "Enter / →",
        &[b_code(KeyCode::Enter, "Enter"), b_code(KeyCode::Right, "→")],
        "Reopen selected prompt",
        "The latest prompt opens automatically; use these keys to reopen the selected text",
        Group::Review,
        &[Context::Prompts],
    ),
    action(
        id::PROMPT_OLDER,
        "[",
        &[b_char('[', "[")],
        "Earlier loaded prompt",
        "Open the previous prompt directly",
        Group::Review,
        &[Context::Prompts],
    ),
    action(
        id::PROMPT_NEWER,
        "]",
        &[b_char(']', "]")],
        "Newer loaded prompt",
        "Open the next prompt directly",
        Group::Review,
        &[Context::Prompts],
    ),
    action(
        id::PROMPT_LATEST,
        "l",
        &[b_char('l', "l")],
        "Latest loaded prompt",
        "Open the newest prompt in the current scope",
        Group::Review,
        &[Context::Prompts],
    ),
    action(
        id::PROMPT_PRESENTATION,
        "z",
        &[b_char('z', "z")],
        "Readable or original",
        "Toggle the stored presentation for the selected request; unnormalized captures show the readable form unavailable",
        Group::Review,
        &[Context::Prompts],
    ),
    action(
        id::PROMPT_BACK,
        "Esc / ←",
        &[b_code(KeyCode::Esc, "Esc"), b_code(KeyCode::Left, "←")],
        "Prompt back one layer",
        "Chooser then reader then Prompts section then the roster",
        Group::Review,
        &[Context::Prompts],
    ),
    action(
        id::PROMPT_MAIN_SESSION,
        "m",
        &[b_char('m', "m")],
        "Main session prompts",
        "Open the verified main session only when the worker anchor proves it belongs to this session",
        Group::Review,
        &[Context::Prompts],
    ),
    action(
        id::PROMPT_EARLIER_PAGE,
        "Tab to Earlier prompts, Enter",
        &[],
        "Load earlier prompts",
        "Load the next retained page; the adapter cap is disclosed and never presented as a complete transcript",
        Group::Review,
        &[Context::Prompts],
    ),
    action(
        id::PROMPT_RETRY,
        "R",
        &[b_char('R', "R")],
        "Retry prompt history",
        "Re-issue the current prompt page at the same exact scope and snapshot",
        Group::Review,
        &[Context::Prompts],
    ),
    action(
        id::TRACES,
        "t",
        &[b_char('t', "t")],
        "Selected session traces",
        "Open traces explicitly linked to the selected session, or to the selected MCP call",
        Group::Review,
        SESSION_CONTEXTS,
    ),
    action(
        id::TURN,
        "T",
        &[b_char('T', "T")],
        "Choose recorded turn",
        "Open one exact retained turn from this page",
        Group::Page,
        &[
            Context::Overview,
            Context::Review,
            Context::Activity,
            Context::Changes,
            Context::Evidence,
        ],
    ),
    action(
        id::MCP_PAYLOAD,
        "M",
        &[b_char('M', "M")],
        "MCP payloads",
        "Inspect retained call payloads where a grant allows",
        Group::Evidence,
        &[
            Context::Review,
            Context::Activity,
            Context::Changes,
            Context::Evidence,
        ],
    ),
    action(
        id::FILE_EDITS,
        "e",
        &[b_char('e', "e")],
        "File edits",
        "Inspect retained file edits for the current turn or review",
        Group::Evidence,
        &[
            Context::Review,
            Context::Activity,
            Context::Changes,
            Context::Evidence,
        ],
    ),
    action(
        id::COMMAND_PAYLOAD,
        "C",
        &[b_char('C', "C")],
        "Command detail",
        "Reveal the verified recorded command invocation for the selected work-log operation, where a grant allows",
        Group::Evidence,
        &[Context::Activity, Context::Changes, Context::Evidence],
    ),
    action(
        id::REVIEW_NOTES,
        "n",
        &[b_char('n', "n")],
        "Review notes and decisions",
        "Record or revise this session's review decision",
        Group::Review,
        &[Context::Review],
    ),
    action(
        id::MARK_REVIEWED,
        "Space",
        &[b_char(' ', "Space"), legacy(b_char('y', "y"))],
        "Mark review acknowledged",
        "Mark this exact review version reviewed (Space; legacy y)",
        Group::Review,
        SESSION_CONTEXTS,
    ),
    action(
        id::OLDER_PAGE,
        "]",
        &[b_char(']', "]")],
        "Older page",
        "Load the next older retained page in the same scope",
        Group::Page,
        SESSION_CONTEXTS,
    ),
    action(
        id::NEWER_PAGE,
        "[",
        &[b_char('[', "[")],
        "Newer page",
        "Return to the previously loaded page",
        Group::Page,
        SESSION_CONTEXTS,
    ),
    action(
        id::LATEST_PAGE,
        "l",
        &[b_char('l', "l")],
        "Latest page",
        "Return to the newest page in the same scope",
        Group::Page,
        SESSION_CONTEXTS,
    ),
    action(
        id::COPY,
        "Ctrl+C",
        &[b_ctrl('c', "Ctrl+C")],
        "Copy selected view",
        "Copy the selected evidence row, loaded view or frozen review receipt; text fields keep the interrupt meaning",
        Group::Evidence,
        SESSION_CONTEXTS,
    ),
    action(
        id::EXPORT,
        "x",
        &[b_char('x', "x")],
        "Export selected view",
        "Prepare a metadata-only export of the selected row, loaded view or frozen review receipt",
        Group::Evidence,
        SESSION_CONTEXTS,
    ),
    action(
        id::REVIEW_REFRESH,
        "R",
        &[b_char('R', "R")],
        "Re-read this review",
        "Re-read the same exact scope and pinned snapshot; late responses for a closed review are discarded",
        Group::Review,
        &[Context::Review],
    ),
    action(
        id::REVIEW_CONTROLS,
        "Tab / Shift+Tab",
        &[
            b_code(KeyCode::Tab, "Tab"),
            legacy(b_code(KeyCode::BackTab, "Shift+Tab")),
        ],
        "Review controls",
        "Move through Earlier, Refresh, Copy, Export, Save task, Excerpt, Draft and Back; Enter or Space activates",
        Group::Review,
        &[Context::Review],
    ),
    action(
        id::REVIEW_SAVE_TASK,
        "",
        &[],
        "Save review as task",
        "Create a bounded task linked to this exact evidence version and open its editor",
        Group::Review,
        &[Context::Review],
    ),
    action(
        id::REVIEW_EXCERPT,
        "o",
        &[b_char('o', "o")],
        "Review excerpts",
        "Choose one recorded check, edit or error excerpt for a task draft",
        Group::Review,
        &[Context::Review],
    ),
    action(
        id::REVIEW_DRAFT,
        "",
        &[],
        "Draft task from review",
        "Open a linked task draft without saving the receipt text",
        Group::Review,
        &[Context::Review],
    ),
    action(
        id::REVIEW_GIT,
        "g",
        &[b_char('g', "g")],
        "Review Git capture",
        "Capture a verified workspace snapshot for this review when a workspace binding is available",
        Group::Review,
        &[Context::Review],
    ),
    action(
        id::REVIEW_MAP,
        "m",
        &[b_char('m', "m")],
        "Map review workspace",
        "Bind one verified checkout to this review before capturing Git",
        Group::Review,
        &[Context::Review],
    ),
    action(
        id::INTERNAL_REVIEWS,
        "v",
        &[b_char('v', "v")],
        "Internal reviews",
        "Include or hide captured internal review metadata",
        Group::Session,
        SESSION_CONTEXTS,
    ),
    action(
        id::WORKFLOW,
        "w",
        &[b_char('w', "w")],
        "Workflow inbox",
        "Pending requests, incidents and delivery settings",
        Group::Workflow,
        SESSION_CONTEXTS,
    ),
    action(
        id::TASKS,
        "b",
        &[b_char('b', "b")],
        "Saved tasks",
        "Open, continue or prepare a saved task handoff",
        Group::Workflow,
        SESSION_CONTEXTS,
    ),
    action(
        id::WORKFLOW_INCIDENTS,
        "Tab",
        &[b_code(KeyCode::Tab, "Tab")],
        "Workflow incidents",
        "Open the exact delivery-incident inventory without changing the request selection",
        Group::Workflow,
        &[Context::Workbench],
    ),
    action(
        id::WORKFLOW_SEEN,
        "r / s",
        &[b_char('r', "r"), b_char('s', "s")],
        "Mark request seen",
        "Acknowledge only this exact pending request; the recorded approval state is unchanged",
        Group::Workflow,
        &[Context::Workbench],
    ),
    action(
        id::ROSTER_LOCATE,
        "L",
        &[b_char('L', "L")],
        "Locate terminal",
        "Jump only if the selected pending request has a verified local tmux destination",
        Group::Workflow,
        &[Context::CommandCenter],
    ),
    action(
        id::WORKFLOW_LOCATE,
        "l",
        &[b_char('l', "l")],
        "Locate request",
        "Show the verified local or configured cross-host attach route, or the exact refusal",
        Group::Workflow,
        &[Context::Workbench],
    ),
    action(
        id::WORKFLOW_RESUME,
        "c",
        &[b_char('c', "c")],
        "Copy resume command",
        "Copy the verified native resume command preview; never execute it",
        Group::Workflow,
        &[Context::Workbench],
    ),
    action(
        id::WORKFLOW_RETRY,
        "T",
        &[b_char('T', "T")],
        "Retry delivery",
        "Retry only the exact failed or unavailable delivery attempt and authority",
        Group::Workflow,
        &[Context::Workbench],
    ),
    action(
        id::WORKFLOW_SETTINGS,
        "S",
        &[b_char('S', "S")],
        "Workflow settings",
        "Edit desktop alerts, thresholds and snooze; a dirty draft arms a discard confirmation",
        Group::Workflow,
        &[Context::Workbench],
    ),
    action(
        id::TASK_SEARCH,
        "/",
        &[b_char('/', "/")],
        "Search saved tasks",
        "Search the loaded task page by title, note, workspace or exact linked run; page-local only",
        Group::Search,
        &[Context::Workbench],
    ),
    action(
        id::TASK_BRIEF,
        "p",
        &[b_char('p', "p")],
        "Task brief",
        "Edit the structured task brief fields with the expected revision",
        Group::Workflow,
        &[Context::Workbench],
    ),
    action(
        id::TASK_DECISIONS,
        "v",
        &[b_char('v', "v")],
        "Task decisions",
        "Choose a decision version or add the next accepted/rejected decision with the expected revision",
        Group::Workflow,
        &[Context::Workbench],
    ),
    action(
        id::TASK_DECISION_ADD,
        "n",
        &[b_char('n', "n")],
        "Add decision",
        "Add a decision version to the selected saved task",
        Group::Workflow,
        &[Context::Workbench],
    ),
    action(
        id::TASK_DECISION_SUPERSEDE,
        "s",
        &[b_char('s', "s")],
        "Supersede decision",
        "Supersede one current decision in this task while preserving prior versions",
        Group::Workflow,
        &[Context::Workbench],
    ),
    action(
        id::HANDOFF_PREVIEW,
        "x",
        &[b_char('x', "x")],
        "Preview handoff",
        "Preview, copy or export one saved handoff; the panel stays open when the destination already exists",
        Group::Workflow,
        &[Context::Workbench],
    ),
    action(
        id::HANDOFF_COPY,
        "c",
        &[b_char('c', "c")],
        "Copy handoff preview",
        "Copy the rendered handoff preview without writing a file",
        Group::Workflow,
        &[Context::Workbench],
    ),
    action(
        id::ATTENTION,
        "!",
        &[b_char('!', "!")],
        "Needs attention",
        "Filter the roster to pending input and recorded attention states",
        Group::Session,
        &[Context::CommandCenter],
    ),
    action(
        id::MARK_SEEN,
        "X",
        &[b_char('X', "X")],
        "Mark request seen",
        "Acknowledge one exact current pending request without resolving it",
        Group::Session,
        &[Context::CommandCenter],
    ),
    action(
        id::REVIEW_FILTER,
        "Y",
        &[b_char('Y', "Y")],
        "To review",
        "Known unreviewed completed, ended, failed or interrupted runs on this page",
        Group::Session,
        &[Context::CommandCenter],
    ),
    action(
        id::GROUP,
        "G",
        &[b_char('G', "G")],
        "Grouping",
        "Cycle project, source and ungrouped roster headings",
        Group::Session,
        &[Context::CommandCenter],
    ),
    action(
        id::TREE,
        "f / h",
        &[b_char('f', "f"), b_char('h', "h")],
        "Tree or flat roster",
        "Toggle hierarchy indentation for troubleshooting",
        Group::Session,
        &[Context::CommandCenter],
    ),
    action(
        id::RESET,
        "a",
        &[b_char('a', "a")],
        "Reset roster filters",
        "Clear time, state, failed/interrupted runs, search and agent/subtree filters; keep grouping",
        Group::Session,
        &[Context::CommandCenter],
    ),
    action(
        id::FAMILY,
        "Alt+↑/↓/→",
        &[
            b_alt(KeyCode::Up, "Alt+↑"),
            b_alt(KeyCode::Down, "Alt+↓"),
            b_alt(KeyCode::Right, "Alt+→"),
        ],
        "Agent family",
        "Parent, first child or next descendant needing attention",
        Group::Session,
        &[Context::CommandCenter],
    ),
    action(
        id::OVERVIEW,
        "g / m",
        &[b_char('g', "g"), b_char('m', "m")],
        "Session overview",
        "Open the exact selected session overview",
        Group::Review,
        &[Context::CommandCenter],
    ),
    action(
        id::SESSION_ACTIVITY,
        "s",
        &[b_char('s', "s"), legacy(b_char('A', "A"))],
        "Session activity",
        "Open the recorded Activity for the exact selected session",
        Group::Review,
        SESSION_CONTEXTS,
    ),
    action(
        id::SESSION_CHANGES,
        "c",
        &[b_char('c', "c")],
        "Session changes",
        "Open proven recorded file change evidence for the exact selected session",
        Group::Review,
        SESSION_CONTEXTS,
    ),
    action(
        id::SESSION_PERMISSIONS,
        "M",
        &[b_char('M', "M")],
        "Session permissions",
        "Open read-only permissions evidence for the exact selected session",
        Group::Review,
        &[Context::CommandCenter],
    ),
    action(
        id::SESSION_USAGE,
        "u",
        &[b_char('u', "u")],
        "Session usage",
        "Open retained usage for the exact selected session",
        Group::Review,
        &[
            Context::CommandCenter,
            Context::Overview,
            Context::Review,
            Context::Activity,
            Context::Changes,
        ],
    ),
    action(
        id::SESSION_METRICS,
        "K",
        &[b_char('K', "K")],
        "All-source Metrics",
        "Open the retained OTLP metric catalog across all authorized metric sources",
        Group::Review,
        &[
            Context::CommandCenter,
            Context::Overview,
            Context::Review,
            Context::Activity,
            Context::Changes,
        ],
    ),
    action(
        id::HOST_NOW,
        "H",
        &[b_char('H', "H")],
        "Host now",
        "Sample permitted local processes and collection status",
        Group::Live,
        &[Context::CommandCenter],
    ),
    action(
        id::INSPECTOR_MODE,
        "m",
        &[b_char('m', "m")],
        "Inspector section",
        "Go to the next session section",
        Group::Review,
        &[
            Context::Overview,
            Context::Activity,
            Context::Changes,
            Context::Evidence,
        ],
    ),
    action(
        id::INSPECTOR_SECTIONS,
        "Tab / Shift+Tab · ←/→",
        &[
            b_code(KeyCode::Tab, "Tab"),
            legacy(b_code(KeyCode::BackTab, "Shift+Tab")),
        ],
        "Switch session section",
        "Switch between Overview, Prompts, Changes, Activity and Usage; specialists open from Inspect",
        Group::Review,
        &[
            Context::Overview,
            Context::Activity,
            Context::Changes,
            Context::Evidence,
        ],
    ),
    action(
        id::MOVE,
        "↑↓",
        &[b_code(KeyCode::Up, "↑"), b_code(KeyCode::Down, "↓")],
        "Select or scroll",
        "Move the current selection or scroll the focused reader",
        Group::Page,
        &[
            Context::CommandCenter,
            Context::Overview,
            Context::Review,
            Context::Activity,
            Context::Changes,
            Context::Evidence,
            Context::Workbench,
            Context::Investigation,
            Context::Prompts,
        ],
    ),
    action(
        id::INSPECT,
        "Enter",
        &[b_code(KeyCode::Enter, "Enter")],
        "Open selected item",
        "Open the exact selected session, row or control",
        Group::Page,
        &[
            Context::CommandCenter,
            Context::Overview,
            Context::Review,
            Context::Activity,
            Context::Changes,
            Context::Evidence,
            Context::Workbench,
        ],
    ),
    action(
        id::STORAGE_SETTINGS,
        "",
        &[],
        "Storage settings",
        "Review storage profile, measured usage and a dry-run cleanup preview",
        Group::Settings,
        ALL_CONTEXTS,
    ),
    action(
        id::BACK,
        "Esc",
        &[b_code(KeyCode::Esc, "Esc")],
        "Back one layer",
        "A chooser owns Escape before its enclosing screen",
        Group::Page,
        BACK_CONTEXTS,
    ),
    action(
        id::QUIT,
        "q",
        &[b_char('q', "q")],
        "Quit",
        "Quit from the cockpit; text fields keep ordinary typing",
        Group::System,
        &[
            Context::CommandCenter,
            Context::Overview,
            Context::Review,
            Context::Activity,
            Context::Changes,
            Context::Evidence,
            Context::Prompts,
            Context::Workbench,
        ],
    ),
];
pub(crate) fn find_action(id: &str) -> Option<&'static Action> {
    ACTIONS.iter().find(|action| action.id == id)
}

/// Actions that have a documented key but no unambiguous palette command
/// (modifier-plus-direction combinations stay on their control).
pub(crate) const PALETTE_EXCLUDED: &[&str] = &[id::FAMILY, id::MOVE];

pub(crate) fn actions(context: Context) -> impl Iterator<Item = &'static Action> {
    ACTIONS
        .iter()
        .filter(move |action| action.contexts.contains(&context))
}

/// The advertised action owning this key in this context. Legacy aliases are
/// deliberately excluded; they remain reachable through their own handlers.
pub(crate) fn action_for_key(context: Context, key: KeyEvent) -> Option<&'static Action> {
    actions(context).find(|action| {
        action
            .bindings
            .iter()
            .any(|binding| binding.advertised && binding.key.matches(key))
    })
}

/// First advertised key label for an action, used by compact footer hints.
pub(crate) fn key_label(id: &str) -> &'static str {
    find_action(id)
        .and_then(|action| {
            action
                .bindings
                .iter()
                .find(|binding| binding.advertised)
                .map(|binding| binding.label)
        })
        .or_else(|| find_action(id).map(|action| action.keys))
        .unwrap_or("")
}

/// A specific advertised label for an action (for compact footers that show
/// an alias such as the colon palette hint).
pub(crate) fn key_label_matching(id: &str, label: &str) -> Option<&'static str> {
    find_action(id).and_then(|action| {
        action
            .bindings
            .iter()
            .find(|binding| binding.advertised && binding.label == label)
            .map(|binding| binding.label)
    })
}

/// Deterministic footer text for a set of inventory identifiers.
pub(crate) fn hint(ids: &[&str]) -> String {
    ids.iter()
        .filter_map(|id| find_action(id))
        .map(|action| {
            if action.keys.is_empty() {
                action.label.to_owned()
            } else {
                format!("{} {}", action.keys, action.label)
            }
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// One scrollable reference section per action group.
#[allow(dead_code)] // Kept for tests and callers that still render the raw registry.
pub(crate) fn help_sections(
    context: Context,
    include: impl Fn(&Action) -> bool,
) -> Vec<(&'static str, Vec<String>)> {
    let mut sections: Vec<(&'static str, Vec<String>)> = Vec::new();
    for action in actions(context).filter(|action| include(action)) {
        let line = if action.keys.is_empty() {
            format!("{}  ·  {}", action.label, action.detail)
        } else {
            format!("{:<14}{}  ·  {}", action.keys, action.label, action.detail)
        };
        match sections
            .iter_mut()
            .find(|(group, _)| *group == action.group.label())
        {
            Some((_, lines)) => lines.push(line),
            None => sections.push((action.group.label(), vec![line])),
        }
    }
    sections
}

pub(crate) fn plain(key: KeyEvent) -> Option<KeyCode> {
    (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT).then_some(key.code)
}

pub(crate) fn interrupt(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('c' | 'C')) && key.modifiers.contains(KeyModifiers::CONTROL)
}

pub(crate) fn palette(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('p' | 'P')) && key.modifiers == KeyModifiers::CONTROL
}

pub(crate) fn review(key: KeyEvent) -> bool {
    matches!(key.code, KeyCode::Char('r' | 'R')) && key.modifiers == KeyModifiers::CONTROL
}

pub(crate) fn back(key: KeyEvent) -> bool {
    key.code == KeyCode::Left && key.modifiers == KeyModifiers::ALT
}

pub(crate) fn is_help(code: KeyCode) -> bool {
    matches!(code, KeyCode::F(1) | KeyCode::Char('?'))
}

/// Enter and Space activate buttons where the platform treats them as one.
pub(crate) fn activate(key: KeyCode) -> bool {
    matches!(key, KeyCode::Enter | KeyCode::Char(' '))
}

/// Printable text keys belong to the focused editor, including `?`, digits,
/// brackets and punctuation.
pub(crate) fn text_key(key: KeyEvent) -> Option<char> {
    if key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
    {
        return None;
    }
    match key.code {
        KeyCode::Char(ch) if !ch.is_control() => Some(ch),
        _ => None,
    }
}

pub(crate) const OLDER: KeyCode = KeyCode::Char(']');
pub(crate) const NEWER: KeyCode = KeyCode::Char('[');
pub(crate) const LATEST: KeyCode = KeyCode::Char('l');

/// Keyboard focus owner used to resolve precedence and `Ctrl+C`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Focus {
    CommandCenter,
    AgentSearch,
    SessionChooser,
    HistoryTable,
    HistorySearch,
    EvidenceInspection,
    HistoryChooser,
    Workbench,
    WorkbenchEditor,
    Investigation,
    ExportForm,
    PrivatePrompt,
    PromptNavigator,
    PromptChooser,
    PromptReader,
    Palette,
    InspectPicker,
    Help,
}

impl Focus {
    /// Text fields keep literal letters, digits, brackets and punctuation.
    pub(crate) fn text_entry(self) -> bool {
        matches!(
            self,
            Self::AgentSearch
                | Self::HistorySearch
                | Self::WorkbenchEditor
                | Self::Investigation
                | Self::ExportForm
                | Self::SessionChooser
                | Self::InspectPicker
        )
    }

    /// A chooser consumes Escape before the enclosing form or screen.
    pub(crate) fn chooser(self) -> bool {
        matches!(
            self,
            Self::SessionChooser
                | Self::HistoryChooser
                | Self::Palette
                | Self::PromptChooser
                | Self::InspectPicker
        )
    }

    /// Public, copyable evidence focus. Private prompts and editors keep the
    /// terminal interrupt meaning for `Ctrl+C`.
    pub(crate) fn copyable(self) -> bool {
        matches!(
            self,
            Self::CommandCenter | Self::HistoryTable | Self::EvidenceInspection
        )
    }

    /// A prompt reader owns Escape and never yields its body to help or
    /// global navigation. It has the same precedence as `PrivatePrompt`.
    pub(crate) fn prompt_reader(self) -> bool {
        matches!(self, Self::PromptReader | Self::PrivatePrompt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_root_destinations_stay_one_to_seven_and_extras_are_explicit() {
        for (key, destination) in [
            ('1', Destination::Agents),
            ('2', Destination::Activity),
            ('3', Destination::Mcp),
            ('4', Destination::Traces),
            ('5', Destination::Host),
            ('6', Destination::Metrics),
            ('7', Destination::Findings),
        ] {
            assert_eq!(self::destination(KeyCode::Char(key)), Some(destination));
        }
        assert_eq!(
            self::destination(KeyCode::Char('9')),
            Some(Destination::Operations)
        );
        assert_eq!(
            self::destination(KeyCode::Char('U')),
            Some(Destination::Usage)
        );
        assert!(NAVIGATION.contains(&('7', Destination::Findings, "Findings")));
        assert!(EXTRA_NAVIGATION.contains(&('U', Destination::Usage, "Usage")));
    }

    #[test]
    fn every_context_has_help_and_every_action_id_is_unique() {
        use std::collections::BTreeSet;
        let mut ids = BTreeSet::new();
        for action in ACTIONS {
            assert!(ids.insert(action.id), "duplicate action {}", action.id);
            assert!(!action.label.is_empty());
            assert!(!action.contexts.is_empty());
        }
        for context in Context::every() {
            let sections = help_sections(*context, |_| true);
            assert!(!sections.is_empty(), "{context:?} has no help");
            assert!(actions(*context).any(|action| action.id == id::HELP));
            assert!(actions(*context).any(|action| action.id == id::PALETTE));
            assert!(actions(*context).any(|action| action.id == id::THEMES));
        }
    }

    #[test]
    fn focus_rules_keep_text_and_chooser_precedence() {
        assert!(Focus::AgentSearch.text_entry());
        assert!(Focus::HistorySearch.text_entry());
        assert!(!Focus::HistoryTable.text_entry());
        assert!(Focus::SessionChooser.chooser());
        assert!(Focus::SessionChooser.text_entry());
        assert!(!Focus::HistoryTable.chooser());
        assert!(Focus::HistoryTable.copyable());
        assert!(!Focus::PrivatePrompt.copyable());
        assert!(activate(KeyCode::Enter) && activate(KeyCode::Char(' ')));
        assert!(!activate(KeyCode::Char('e')));
        assert_eq!(
            text_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE)),
            Some('?')
        );
        assert_eq!(
            text_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL)),
            None
        );
    }

    #[test]
    fn footer_hints_come_from_the_inventory() {
        let hint = hint(&[id::GO_AGENTS, id::THEMES, id::HELP]);
        assert!(hint.contains("1 All agents"));
        assert!(hint.contains("F2 Themes"));
        assert!(hint.contains("F1 / ? Contextual help"));
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(ch: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(ch), KeyModifiers::CONTROL)
    }

    #[test]
    fn primary_contract_keys_are_registered_in_their_contexts() {
        for (context, key, expected) in [
            (
                Context::CommandCenter,
                key(KeyCode::Char('c')),
                id::SESSION_CHANGES,
            ),
            (
                Context::CommandCenter,
                key(KeyCode::Char('s')),
                id::SESSION_ACTIVITY,
            ),
            (
                Context::CommandCenter,
                key(KeyCode::Char(' ')),
                id::MARK_REVIEWED,
            ),
            (Context::Overview, key(KeyCode::Char('r')), id::REPLY),
            (
                Context::Overview,
                key(KeyCode::Char('c')),
                id::SESSION_CHANGES,
            ),
            (
                Context::Overview,
                key(KeyCode::Char('s')),
                id::SESSION_ACTIVITY,
            ),
            (
                Context::Overview,
                key(KeyCode::Char('a')),
                id::MANAGE_REPLY_ACCESS,
            ),
            (
                Context::Overview,
                key(KeyCode::Char(' ')),
                id::MARK_REVIEWED,
            ),
            (Context::Review, key(KeyCode::Char(' ')), id::MARK_REVIEWED),
            (
                Context::Review,
                key(KeyCode::Char('c')),
                id::SESSION_CHANGES,
            ),
            (
                Context::Review,
                key(KeyCode::Char('s')),
                id::SESSION_ACTIVITY,
            ),
            (
                Context::Activity,
                key(KeyCode::Char('c')),
                id::SESSION_CHANGES,
            ),
            (
                Context::Changes,
                key(KeyCode::Char('s')),
                id::SESSION_ACTIVITY,
            ),
            (
                Context::Evidence,
                key(KeyCode::Char('c')),
                id::SESSION_CHANGES,
            ),
            (Context::Overview, key(KeyCode::Char('?')), id::HELP),
            (Context::Overview, ctrl('p'), id::PALETTE),
            (Context::Overview, key(KeyCode::Char('q')), id::QUIT),
            (Context::Overview, key(KeyCode::Esc), id::BACK),
            (Context::Overview, key(KeyCode::Enter), id::INSPECT),
            (Context::Overview, key(KeyCode::Up), id::MOVE),
            (Context::Overview, key(KeyCode::Down), id::MOVE),
            (Context::Review, key(KeyCode::Tab), id::REVIEW_CONTROLS),
            (Context::Overview, key(KeyCode::Tab), id::INSPECTOR_SECTIONS),
        ] {
            assert_eq!(
                action_for_key(context, key).map(|action| action.id),
                Some(expected),
                "{context:?} {key:?}"
            );
        }
        // Legacy aliases stay reachable but are not advertised.
        assert!(
            find_action(id::SESSION_ACTIVITY)
                .unwrap()
                .bindings
                .iter()
                .any(|binding| !binding.advertised
                    && matches!(binding.key, KeyPattern::Plain(KeyCode::Char('A'))))
        );
        assert!(
            find_action(id::MARK_REVIEWED)
                .unwrap()
                .bindings
                .iter()
                .any(|binding| !binding.advertised
                    && matches!(binding.key, KeyPattern::Plain(KeyCode::Char('y'))))
        );
        assert!(action_for_key(Context::Overview, key(KeyCode::Char('y'))).is_none());
    }

    #[test]
    fn advertised_bindings_are_unique_per_context_and_declare_display_keys() {
        use std::collections::BTreeSet;
        for context in Context::every() {
            if *context == Context::Workbench {
                // Workflow, tasks and handoffs are stateful subviews; their
                // availability is resolved at runtime and tested in workspace.
                continue;
            }
            let mut seen = BTreeSet::new();
            for action in actions(*context) {
                for binding in action.bindings.iter().filter(|binding| binding.advertised) {
                    let token = format!("{:?}", binding.key);
                    assert!(
                        seen.insert(token.clone()),
                        "duplicate key {token} in {context:?} for {}",
                        action.id
                    );
                    assert!(
                        !action.keys.is_empty(),
                        "{} advertises a binding with no display key",
                        action.id
                    );
                }
                assert!(!action.label.is_empty());
                assert!(!action.detail.is_empty());
                assert!(find_action(action.id).is_some());
            }
        }
    }

    #[test]
    fn every_action_id_is_handled_by_the_palette_and_has_one_context() {
        use std::collections::BTreeSet;
        let mut handled = BTreeSet::new();
        for action in ACTIONS {
            assert!(
                handled.insert(action.id),
                "duplicate action id {}",
                action.id
            );
            assert!(!action.contexts.is_empty(), "{} has no context", action.id);
            let palette_allowed =
                action.id != id::PALETTE && !PALETTE_EXCLUDED.contains(&action.id);
            if palette_allowed {
                assert!(!action.label.is_empty() && !action.detail.is_empty());
            }
            if !action.bindings.is_empty() {
                assert!(action.bindings.iter().any(|binding| binding.advertised));
            }
        }
    }
}
