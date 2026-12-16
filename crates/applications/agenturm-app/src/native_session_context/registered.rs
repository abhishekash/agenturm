//! Composition and delivery of configured native label formats. No format parsing here.
//!
//! Registration seam for the D-009 provider tickets (D-010 composes):
//! each harness crate exports one `SESSION_ROSTER: Registration` from its
//! library root — `reader.format` is the packaged roster format id,
//! `reader.default_plugin` is the packaged plugin id, `witnessed` is set
//! only when the reader needs admitted-owner attestation, and
//! `companions_current` is set only by readers whose companion files (e.g.
//! a SQLite WAL) are revalidated at delivery instead of a frozen stamp.
//! Rich per-owner metadata is composed through the additive
//! `RichRegistration` capability; legacy plugins remain source-compatible.
//! Codex is registered as a host-only page projection because retained state
//! metadata and page-wide ambiguity are not per-file labels.

use super::codex::CODEX_PAGE;
use super::shared::{label, workspace};
use super::{NativeContext, SessionKey, page_worker_id};
use crate::discovery::{AuthorizedSource, SourceAuthority};
use agenturm_kernel::ExtensionId;
use agenturm_roster_api::{
    LabelRead, Labels, OwnerEventLookup, Registration, RichLabels, RichReader, RichRegistration,
    RichSessionLabel, SessionOwnerKey,
};
use agenturm_store::{FileIdentity, RegularFile, SessionPage, Store};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Pi session-info labels (`pi-session-info/1`).
pub(super) const PI_REGISTRATION: Registration = agenturm_pi_harness::SESSION_ROSTER;

/// Claude Code transcript labels (`claude-transcript/1`).
pub(super) const CLAUDE_REGISTRATION: Registration = agenturm_claude_harness::SESSION_ROSTER;

/// OpenCode session_v2 labels (`opencode-session-v2/1`), witnessed against
/// admitted history and revalidated against the database/WAL epoch.
pub(super) const OPENCODE_REGISTRATION: Registration = agenturm_opencode_harness::SESSION_ROSTER;

/// Kiro transcript labels (`kiro-session-messages/1`), identity fence only.
pub(super) const KIRO_REGISTRATION: Registration = agenturm_kiro_harness::SESSION_ROSTER;

static PI_RICH: RichRegistration = RichRegistration {
    reader: RichReader {
        format: "pi-session-info/1",
        default_plugin: "example.rust-pi-harness",
        read: pi_rich_read,
        companions_current: None,
    },
    witnessed: None,
};

static CLAUDE_RICH: RichRegistration = RichRegistration {
    reader: RichReader {
        format: "claude-transcript/1",
        default_plugin: "example.rust-claude-harness",
        read: claude_rich_read,
        companions_current: None,
    },
    witnessed: None,
};

static OPENCODE_RICH: RichRegistration = RichRegistration {
    reader: RichReader {
        format: "opencode-session-v2/1",
        default_plugin: "example.rust-opencode-harness",
        read: opencode_rich_read,
        companions_current: agenturm_opencode_harness::SESSION_LABELS.companions_current,
    },
    witnessed: Some(opencode_rich_witnessed),
};

static KIRO_RICH: RichRegistration = RichRegistration {
    reader: RichReader {
        format: "kiro-session-messages/1",
        default_plugin: "example.rust-kiro-harness",
        read: kiro_rich_read,
        companions_current: None,
    },
    witnessed: None,
};

pub(super) struct RegistrationEntry {
    pub(super) legacy: &'static Registration,
    pub(super) rich: Option<&'static RichRegistration>,
}

const READERS: &[RegistrationEntry] = &[
    RegistrationEntry {
        legacy: &PI_REGISTRATION,
        rich: Some(&PI_RICH),
    },
    RegistrationEntry {
        legacy: &CLAUDE_REGISTRATION,
        rich: Some(&CLAUDE_RICH),
    },
    RegistrationEntry {
        legacy: &OPENCODE_REGISTRATION,
        rich: Some(&OPENCODE_RICH),
    },
    RegistrationEntry {
        legacy: &KIRO_REGISTRATION,
        rich: Some(&KIRO_RICH),
    },
];

const BUDGET_PER_FORMAT: u64 = 32 * 1024 * 1024;

pub(super) fn entry(plugin: &str, format: Option<&str>) -> Option<&'static RegistrationEntry> {
    READERS.iter().find(|entry| {
        let (registered_format, default_plugin) = match entry.rich {
            Some(rich) => (rich.reader.format, rich.reader.default_plugin),
            None => (
                entry.legacy.reader.format,
                entry.legacy.reader.default_plugin,
            ),
        };
        format.map_or(default_plugin == plugin, |id| registered_format == id)
    })
}

#[cfg(test)]
pub(super) fn collect_rich_for_test(
    store: &Store,
    page: &SessionPage,
    sources: Vec<(&AuthorizedSource, &'static RichRegistration)>,
) -> Vec<Group> {
    let owners = page_owners(page);
    let mut budgets = BTreeMap::new();
    sources
        .into_iter()
        .filter_map(|(source, rich)| {
            let sessions = owners.get(source.source_id.as_str())?;
            collect_one(
                store,
                page.snapshot_id,
                source,
                sessions,
                SourceReader::Rich(rich),
                &mut budgets,
            )
        })
        .collect()
}

/// Legacy reader lookup retained for existing plugin contract tests.
#[cfg(test)]
pub(super) fn reader(plugin: &str, format: Option<&str>) -> Option<&'static Registration> {
    READERS.iter().find_map(|entry| {
        let reader = &entry.legacy.reader;
        format
            .map_or(reader.default_plugin == plugin, |id| reader.format == id)
            .then_some(entry.legacy)
    })
}

fn rebuilt<'a>(
    request: LabelRead<'a>,
    owners: &'a BTreeMap<String, Option<String>>,
) -> LabelRead<'a> {
    LabelRead {
        path: request.path,
        file: request.file,
        cursor: request.cursor,
        owners,
        byte_budget: request.byte_budget,
    }
}

fn legacy_to_rich(labels: Labels, owners: &BTreeMap<String, Option<String>>) -> RichLabels {
    labels
        .into_iter()
        .map(|(session, label)| {
            let worker_id = owners.get(&session).cloned().flatten();
            (
                SessionOwnerKey {
                    session_id: session,
                    worker_id,
                },
                RichSessionLabel {
                    title: label.title,
                    inferred_title: None,
                    workspace: label.workspace,
                    agent_name: None,
                    agent_role: None,
                    agent_path: None,
                    model_provider: None,
                    partial_title: label.partial_title,
                    updated_at_unix_ns: label.updated_at_unix_ns,
                },
            )
        })
        .collect()
}

fn pi_rich_read(request: LabelRead<'_>) -> RichLabels {
    let owners = request.owners.clone();
    let projections = agenturm_pi_harness::project_session(rebuilt(request, &owners));
    projections
        .into_iter()
        .map(|(session, projection)| {
            let worker_id = owners.get(&session).cloned().flatten();
            (
                SessionOwnerKey {
                    session_id: session,
                    worker_id,
                },
                RichSessionLabel {
                    title: projection.label.title,
                    inferred_title: projection.inferred_title,
                    workspace: projection.label.workspace,
                    agent_name: None,
                    agent_role: None,
                    agent_path: None,
                    model_provider: None,
                    partial_title: projection.label.partial_title,
                    updated_at_unix_ns: projection.label.updated_at_unix_ns,
                },
            )
        })
        .collect()
}

fn claude_rich_read(request: LabelRead<'_>) -> RichLabels {
    let owners = request.owners.clone();
    let projections = agenturm_claude_harness::project_session(rebuilt(request, &owners));
    projections
        .into_iter()
        .map(|(session, projection)| {
            let worker_id = owners.get(&session).cloned().flatten();
            (
                SessionOwnerKey {
                    session_id: session,
                    worker_id,
                },
                RichSessionLabel {
                    title: projection.label.title,
                    inferred_title: projection.inferred_title,
                    workspace: projection.label.workspace,
                    agent_name: projection.agent_name,
                    agent_role: None,
                    agent_path: None,
                    model_provider: None,
                    partial_title: projection.label.partial_title,
                    updated_at_unix_ns: projection.label.updated_at_unix_ns,
                },
            )
        })
        .collect()
}

fn opencode_rich_read(request: LabelRead<'_>) -> RichLabels {
    let owners = request.owners.clone();
    let labels = (agenturm_opencode_harness::SESSION_LABELS.read)(rebuilt(request, &owners));
    legacy_to_rich(labels, &owners)
}

fn opencode_rich_witnessed(
    request: LabelRead<'_>,
    admitted: &mut OwnerEventLookup<'_>,
) -> RichLabels {
    let owners = request.owners.clone();
    let witnessed = agenturm_opencode_harness::SESSION_ROSTER
        .witnessed
        .expect("OpenCode witnessed registration");
    let labels = witnessed(rebuilt(request, &owners), admitted);
    legacy_to_rich(labels, &owners)
}

fn kiro_rich_read(request: LabelRead<'_>) -> RichLabels {
    let owners = request.owners.clone();
    let labels = (agenturm_kiro_harness::SESSION_LABELS.read)(rebuilt(request, &owners));
    legacy_to_rich(labels, &owners)
}

/// Public super trait used by registered host-only page projections.
pub(super) trait PageRevalidator {
    fn deliver(self: Box<Self>, current: &Store, out: &mut BTreeMap<SessionKey, NativeContext>);
}

pub(super) struct PageRegistration {
    pub(super) format: &'static str,
    pub(super) default_plugin: &'static str,
    pub(super) collect: fn(&PageRequest<'_>) -> Option<Box<dyn PageRevalidator>>,
}

pub(super) struct PageRequest<'a> {
    pub(super) store: &'a Store,
    pub(super) page: &'a SessionPage,
    pub(super) authority: &'a SourceAuthority,
    pub(super) sources: &'a [AuthorizedSource],
}

const PAGE_REGISTRATIONS: &[PageRegistration] = &[CODEX_PAGE];

pub(super) struct Group {
    source: ExtensionId,
    path: PathBuf,
    cursor: String,
    identity: FileIdentity,
    companions_current: Option<fn(&Path, &str) -> bool>,
    labels: RichLabels,
}

#[cfg(test)]
pub(super) fn collect(
    store: &Store,
    page: &SessionPage,
    sources: Vec<(&AuthorizedSource, &'static Registration)>,
) -> Vec<Group> {
    let owners = page_owners(page);
    let newest = page_newest(page);
    let mut sources = sources;
    sources.sort_by_key(|(source, _)| {
        std::cmp::Reverse(newest.get(source.source_id.as_str()).copied().unwrap_or(0))
    });
    let mut budgets = BTreeMap::new();
    sources
        .into_iter()
        .filter_map(|(source, registration)| {
            let sessions = owners.get(source.source_id.as_str())?;
            collect_one(
                store,
                page.snapshot_id,
                source,
                sessions,
                SourceReader::Legacy(registration),
                &mut budgets,
            )
        })
        .collect()
}

pub(super) fn collect_contexts(
    store: &Store,
    page: &SessionPage,
    authority: &SourceAuthority,
    sources: &[AuthorizedSource],
) -> (Vec<Group>, Vec<Box<dyn PageRevalidator>>) {
    let owners = page_owners(page);
    let newest = page_newest(page);
    let mut sorted: Vec<&AuthorizedSource> = sources.iter().collect();
    sorted.sort_by_key(|source| {
        std::cmp::Reverse(newest.get(source.source_id.as_str()).copied().unwrap_or(0))
    });
    let mut budgets = BTreeMap::new();
    let groups = sorted
        .into_iter()
        .filter_map(|source| {
            let sessions = owners.get(source.source_id.as_str())?;
            let format = authority
                .roster_formats
                .get(&source.plugin_id)
                .map(AsRef::as_ref);
            let entry = entry(&source.plugin_id, format)?;
            let reader = match entry.rich {
                Some(rich) => SourceReader::Rich(rich),
                None => SourceReader::Legacy(entry.legacy),
            };
            collect_one(
                store,
                page.snapshot_id,
                source,
                sessions,
                reader,
                &mut budgets,
            )
        })
        .collect();
    let request = PageRequest {
        store,
        page,
        authority,
        sources,
    };
    let pages = PAGE_REGISTRATIONS
        .iter()
        .filter(|registration| page_registration_applies(registration, &request))
        .filter_map(|registration| (registration.collect)(&request))
        .collect();
    (groups, pages)
}

fn page_registration_applies(registration: &PageRegistration, request: &PageRequest<'_>) -> bool {
    let bound = request
        .sources
        .iter()
        .map(|source| (source.source_id.as_str(), source.plugin_id.as_str()))
        .collect::<BTreeMap<_, _>>();
    request.page.sessions.iter().any(|session| {
        let source_id = session.harness_id.as_str();
        let Some(plugin) = bound.get(source_id) else {
            // Unbound rows can still bind retained missing-rollout metadata
            // through the authorized home and exact derived source identity.
            return true;
        };
        let format = request
            .authority
            .roster_formats
            .get(*plugin)
            .map(AsRef::as_ref);
        format.map_or(registration.default_plugin == *plugin, |format| {
            registration.format == format
        })
    })
}

fn page_owners(page: &SessionPage) -> BTreeMap<String, BTreeMap<String, Option<String>>> {
    let mut owners = BTreeMap::<String, BTreeMap<String, Option<String>>>::new();
    for session in &page.sessions {
        owners
            .entry(session.harness_id.as_str().to_owned())
            .or_default()
            .insert(session.session_id.clone(), page_worker_id(session));
    }
    owners
}

fn page_newest(page: &SessionPage) -> BTreeMap<&str, u64> {
    let mut newest = BTreeMap::new();
    for session in &page.sessions {
        let last = newest.entry(session.harness_id.as_str()).or_insert(0);
        *last = (*last).max(session.observed_at_unix_ns);
    }
    newest
}

enum SourceReader {
    Legacy(&'static Registration),
    Rich(&'static RichRegistration),
}

fn collect_one(
    store: &Store,
    snapshot: agenturm_kernel::ReadSnapshot,
    source: &AuthorizedSource,
    sessions: &BTreeMap<String, Option<String>>,
    reader: SourceReader,
    budgets: &mut BTreeMap<&'static str, u64>,
) -> Option<Group> {
    let (format, default_plugin, companions_current) = match reader {
        SourceReader::Legacy(registration) => (
            registration.reader.format,
            registration.reader.default_plugin,
            registration.reader.companions_current,
        ),
        SourceReader::Rich(registration) => (
            registration.reader.format,
            registration.reader.default_plugin,
            registration.reader.companions_current,
        ),
    };
    let _ = default_plugin;
    let source_id = ExtensionId::parse(&source.source_id).ok()?;
    let cursor = store.source_cursor(&source.source_id).ok()??;
    let mut regular = RegularFile::open_no_follow(&source.source_root).ok()?;
    let identity = regular.identity();
    let budget = budgets.entry(format).or_insert(BUDGET_PER_FORMAT);
    let mut labels = match reader {
        SourceReader::Legacy(registration) => {
            let request = LabelRead {
                path: &source.source_root,
                file: regular.file_mut(),
                cursor: &cursor,
                owners: sessions,
                byte_budget: budget,
            };
            let labels = match registration.witnessed {
                None => (registration.reader.read)(request),
                Some(read) => {
                    let mut remaining = sessions.len();
                    read(request, &mut |session, event| {
                        let Some(worker) = sessions.get(session) else {
                            return false;
                        };
                        if remaining == 0 {
                            return false;
                        }
                        remaining -= 1;
                        store
                            .contains_owner_event_at_snapshot(
                                &source_id,
                                session,
                                worker.as_deref(),
                                event,
                                snapshot,
                            )
                            .unwrap_or(false)
                    })
                }
            };
            legacy_to_rich(labels, sessions)
        }
        SourceReader::Rich(registration) => {
            let request = LabelRead {
                path: &source.source_root,
                file: regular.file_mut(),
                cursor: &cursor,
                owners: sessions,
                byte_budget: budget,
            };
            match registration.witnessed {
                None => (registration.reader.read)(request),
                Some(read) => {
                    let mut remaining = sessions.len();
                    read(request, &mut |session, event| {
                        let Some(worker) = sessions.get(session) else {
                            return false;
                        };
                        if remaining == 0 {
                            return false;
                        }
                        remaining -= 1;
                        store
                            .contains_owner_event_at_snapshot(
                                &source_id,
                                session,
                                worker.as_deref(),
                                event,
                                snapshot,
                            )
                            .unwrap_or(false)
                    })
                }
            }
        }
    };
    labels.retain(|key, _| {
        sessions
            .get(&key.session_id)
            .is_some_and(|worker| worker == &key.worker_id)
    });
    if labels.is_empty() || (companions_current.is_none() && !regular.is_unchanged()) {
        return None;
    }
    Some(Group {
        source: source_id,
        path: source.source_root.clone(),
        cursor,
        identity,
        companions_current,
        labels,
    })
}

impl Group {
    pub(super) fn deliver(self, current: &Store, out: &mut BTreeMap<SessionKey, NativeContext>) {
        let stored = current.source_cursor(self.source.as_str()).ok().flatten();
        if stored.is_none() {
            return;
        }
        if self.companions_current.is_none()
            && (stored.as_deref() != Some(&self.cursor)
                || !RegularFile::open_no_follow(&self.path)
                    .is_ok_and(|fresh| self.identity.matches(fresh.file())))
        {
            return;
        }
        if self
            .companions_current
            .is_some_and(|check| !check(&self.path, &self.cursor))
        {
            return;
        }
        for (owner, fields) in self.labels {
            let context = NativeContext {
                title: label(fields.title.as_deref()),
                inferred_title: label(fields.inferred_title.as_deref()),
                workspace: workspace(fields.workspace.as_deref()),
                agent_name: label(fields.agent_name.as_deref()),
                agent_role: label(fields.agent_role.as_deref()),
                agent_path: label(fields.agent_path.as_deref()),
                model_provider: label(fields.model_provider.as_deref()),
                partial_title: fields.partial_title,
                native_updated_at_unix_ns: fields.updated_at_unix_ns,
            };
            let has_metadata = context.title.is_some()
                || context.inferred_title.is_some()
                || context.workspace.is_some()
                || context.agent_name.is_some()
                || context.agent_role.is_some()
                || context.agent_path.is_some()
                || context.model_provider.is_some()
                || context.partial_title
                || context.native_updated_at_unix_ns.is_some();
            if has_metadata {
                out.insert(
                    SessionKey::new(self.source.clone(), owner.session_id, owner.worker_id),
                    context,
                );
            }
        }
    }
}
