//! Composition and delivery of configured native label formats. No format parsing here.
use super::{
    AuthorizedSource, ExtensionId, Metadata, NativeContext, PathBuf, SessionKey, SessionPage,
    Store, label, open_member, safe_display, same_stamp, workspace,
};
use agenturm_roster_api::{LabelRead, Labels, Reader, Registration};
use std::collections::BTreeMap;

const READERS: &[Registration] = &[
    Registration {
        reader: agenturm_pi_harness::SESSION_LABELS,
        witnessed: None,
    },
    agenturm_opencode_harness::SESSION_ROSTER,
];
const BUDGET_PER_FORMAT: u64 = 32 * 1024 * 1024;

pub(super) fn reader(plugin: &str, format: Option<&str>) -> Option<&'static Registration> {
    READERS.iter().find(|r| {
        format.map_or(r.reader.default_plugin == plugin, |id| {
            r.reader.format == id
        })
    })
}

pub(super) struct Group {
    source: ExtensionId,
    path: PathBuf,
    cursor: String,
    stamp: Metadata,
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
            let mut file = open_member(&source.source_root)?;
            let stamp = file.metadata().ok()?;
            let request = LabelRead {
                path: &source.source_root,
                file: &mut file,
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
            // the file stamp, which changes on every native write.
            if labels.is_empty()
                || (registration.reader.companions_current.is_none() && !same_stamp(&file, &stamp))
            {
                return None;
            }
            Some(Group {
                source: source_id,
                path: source.source_root.clone(),
                cursor,
                stamp,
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
                || !open_member(&self.path).is_some_and(|f| same_stamp(&f, &self.stamp)))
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
