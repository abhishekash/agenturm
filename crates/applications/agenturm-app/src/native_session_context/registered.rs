//! Composition and delivery of configured native label formats. No format parsing here.
//!
//! Registration seam for the D-009 provider tickets (D-010 composes):
//! each harness crate exports one `SESSION_ROSTER: Registration` from its
//! library root — `reader.format` is the packaged roster format id,
//! `reader.default_plugin` is the packaged plugin id, `witnessed` is set
//! only when the reader needs admitted-owner attestation, and
//! `companions_current` is set only by readers whose companion files (e.g.
//! a SQLite WAL) are revalidated at delivery instead of a frozen stamp.
//! D-010 composes a new reader by adding one named const below plus one
//! `READERS` entry; D-009 owners need no other change in this directory.
//! Until a provider is composed here, its sources receive no registered
//! enrichment (the Linux Codex/Claude candidate paths are unaffected).

use super::shared::{label, safe_display, workspace};
use super::{NativeContext, SessionKey};
use crate::discovery::AuthorizedSource;
use agenturm_kernel::ExtensionId;
use agenturm_roster_api::{LabelRead, Labels, Reader, Registration};
use agenturm_store::{FileIdentity, RegularFile, SessionPage, Store};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Pi session-info labels (`pi-session-info/1`).
pub(super) const PI_REGISTRATION: Registration = Registration {
    reader: agenturm_pi_harness::SESSION_LABELS,
    witnessed: None,
};

/// OpenCode session_v2 labels (`opencode-session-v2/1`), witnessed against
/// admitted history and revalidated against the database/WAL epoch.
pub(super) const OPENCODE_REGISTRATION: Registration = agenturm_opencode_harness::SESSION_ROSTER;

const READERS: &[&Registration] = &[&PI_REGISTRATION, &OPENCODE_REGISTRATION];
const BUDGET_PER_FORMAT: u64 = 32 * 1024 * 1024;

pub(super) fn reader(plugin: &str, format: Option<&str>) -> Option<&'static Registration> {
    READERS.iter().copied().find(|r| {
        format.map_or(r.reader.default_plugin == plugin, |id| {
            r.reader.format == id
        })
    })
}

pub(super) struct Group {
    source: ExtensionId,
    path: PathBuf,
    cursor: String,
    identity: FileIdentity,
    reader: &'static Reader,
    labels: Labels,
}

pub(super) fn collect(
    store: &Store,
    page: &SessionPage,
    mut sources: Vec<(&AuthorizedSource, &'static Registration)>,
) -> Vec<Group> {
    if sources.is_empty() {
        return Vec::new();
    }
    let mut owners = BTreeMap::<_, BTreeMap<_, _>>::new();
    let mut newest = BTreeMap::new();
    for session in &page.sessions {
        let source = session.harness_id.as_str();
        let last = newest.entry(source).or_insert(0);
        *last = (*last).max(session.observed_at_unix_ns);
        owners.entry(source).or_default().insert(
            session.session_id.clone(),
            session
                .lifecycle
                .as_ref()
                .and_then(|life| life.worker_id.clone()),
        );
    }
    sources.sort_by_key(|(source, _)| {
        std::cmp::Reverse(newest.get(source.source_id.as_str()).copied())
    });
    let mut budgets = BTreeMap::new();
    sources
        .into_iter()
        .filter_map(|(source, registration)| {
            let reader = &registration.reader;
            let source_id = ExtensionId::parse(&source.source_id).ok()?;
            let sessions = owners.get(source.source_id.as_str())?;
            let cursor = store.source_cursor(&source.source_id).ok()??;
            let mut regular = RegularFile::open_no_follow(&source.source_root).ok()?;
            let identity = regular.identity();
            let request = LabelRead {
                path: &source.source_root,
                file: regular.file_mut(),
                cursor: &cursor,
                owners: sessions,
                byte_budget: budgets.entry(reader.format).or_insert(BUDGET_PER_FORMAT),
            };
            let mut labels = match registration.witnessed {
                None => (reader.read)(request),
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
                                page.snapshot_id,
                            )
                            .unwrap_or(false)
                    })
                }
            };
            labels.retain(|id, _| sessions.contains_key(id));
            // Providers with a current-file checker (the live SQLite roster)
            // validate the same database epoch at delivery instead of freezing
            // the file stamp, which changes on every native write. All other
            // readers must leave the exact opened file unchanged.
            if labels.is_empty()
                || (registration.reader.companions_current.is_none() && !regular.is_unchanged())
            {
                return None;
            }
            Some(Group {
                source: source_id,
                path: source.source_root.clone(),
                cursor,
                identity,
                reader,
                labels,
            })
        })
        .collect()
}

fn clean_field(raw: Option<String>) -> Option<String> {
    let text = raw?;
    if !safe_display(&text) {
        return None;
    }
    agenturm_store::bounded_text_preview(text, 4096).ok()
}

impl Group {
    pub(super) fn deliver(self, current: &Store, out: &mut BTreeMap<SessionKey, NativeContext>) {
        let stored = current.source_cursor(self.source.as_str()).ok().flatten();
        if stored.is_none() {
            return;
        }
        if self.reader.companions_current.is_none()
            && (stored.as_deref() != Some(&self.cursor)
                || !RegularFile::open_no_follow(&self.path)
                    .is_ok_and(|fresh| self.identity.matches(fresh.file())))
        {
            return;
        }
        if self
            .reader
            .companions_current
            .is_some_and(|check| !check(&self.path, &self.cursor))
        {
            return;
        }
        for (session, fields) in self.labels {
            let title = label(clean_field(fields.title).as_deref());
            let workspace = workspace(clean_field(fields.workspace).as_deref());
            out.insert(
                (self.source.clone(), session),
                NativeContext {
                    title,
                    workspace,
                    partial_title: fields.partial_title,
                    native_updated_at_unix_ns: fields.updated_at_unix_ns,
                    ..NativeContext::default()
                },
            );
        }
    }
}
