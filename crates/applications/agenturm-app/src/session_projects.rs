//! Optional roster groups from explicit operator-saved task workspaces.

use crate::native_session_context::SessionKey;
use agenturm_store::{SessionPage, Store, WorkspaceAnchor, WorkspaceLedger};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub(super) fn load(
    store: Option<&Store>,
    workspace: &Path,
    page: &SessionPage,
) -> BTreeMap<SessionKey, String> {
    let Some(store) = store.filter(|_| !page.sessions.is_empty()) else {
        return BTreeMap::new();
    };
    let keys = page
        .sessions
        .iter()
        .map(SessionKey::for_page_session)
        .collect();
    let roots = WorkspaceLedger::open(workspace)
        .and_then(|ledger| ledger.session_task_project_roots(store, page.snapshot_id))
        .unwrap_or_default();
    projects(&keys, roots)
}

fn projects(
    keys: &BTreeSet<SessionKey>,
    roots: Vec<(WorkspaceAnchor, Option<String>)>,
) -> BTreeMap<SessionKey, String> {
    let mut values = BTreeMap::<_, Option<String>>::new();
    for (anchor, root) in roots {
        let matching: Vec<&SessionKey> = keys
            .iter()
            .filter(|key| {
                key.source == anchor.harness_id
                    && key.session_id == anchor.session_id
                    && anchor
                        .worker_id
                        .as_deref()
                        .is_none_or(|worker| key.worker_id.as_deref() == Some(worker))
            })
            .collect();
        for key in matching {
            values
                .entry(key.clone())
                .and_modify(|prior| {
                    if *prior != root {
                        *prior = None;
                    }
                })
                .or_insert_with(|| root.clone());
        }
    }
    values
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| (key, value)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::ExtensionId;

    #[test]
    fn project_candidates_require_an_exact_unambiguous_session_root() {
        let anchor = |source: &str, session: &str| WorkspaceAnchor {
            harness_id: ExtensionId::parse(source).unwrap(),
            session_id: session.into(),
            worker_id: None,
            turn_id: None,
        };
        let a = anchor("harness.codex", "same");
        let b = anchor("harness.pi", "same");
        let c = anchor("harness.codex", "third");
        let d = anchor("harness.codex", "fourth");
        let foreign = anchor("harness.kiro", "same");
        let key = |anchor: &WorkspaceAnchor| {
            SessionKey::new(
                anchor.harness_id.clone(),
                anchor.session_id.clone(),
                anchor.worker_id.clone(),
            )
        };
        let keys = [&a, &b, &c, &d].into_iter().map(key).collect();
        let roots = vec![
            (a.clone(), Some("/work/codex".into())),
            (b.clone(), Some("/work/pi".into())),
            (a.clone(), Some("/work/codex".into())),
            (foreign, Some("/unloaded".into())),
            (b.clone(), Some("/work/conflict".into())),
            (b.clone(), Some("/work/pi".into())),
            (c.clone(), Some("/work/third".into())),
            (c.clone(), None),
            (c, Some("/work/third".into())),
        ];
        let observed = projects(&keys, roots);
        assert_eq!(observed, [(key(&a), "/work/codex".into())].into());
    }

    #[test]
    fn worker_projects_do_not_borrow_session_workspace_and_missing_stays_absent() {
        let session = SessionKey::new(ExtensionId::parse("harness.codex").unwrap(), "shared", None);
        let worker = SessionKey::new(
            ExtensionId::parse("harness.codex").unwrap(),
            "shared",
            Some("child".into()),
        );
        let keys = BTreeSet::from([session.clone(), worker.clone()]);
        assert!(projects(&keys, vec![]).is_empty());
        assert_eq!(
            projects(
                &keys,
                vec![(
                    WorkspaceAnchor {
                        harness_id: ExtensionId::parse("harness.codex").unwrap(),
                        session_id: "shared".into(),
                        worker_id: Some("child".into()),
                        turn_id: Some("turn".into()),
                    },
                    Some("/work/worker".into()),
                )]
            ),
            BTreeMap::from([(worker.clone(), "/work/worker".into())]),
            "a worker anchor resolves only the exact worker owner"
        );
        assert_eq!(
            projects(
                &keys,
                vec![(
                    WorkspaceAnchor {
                        harness_id: ExtensionId::parse("harness.codex").unwrap(),
                        session_id: "shared".into(),
                        worker_id: None,
                        turn_id: None,
                    },
                    Some("/work/session".into()),
                )]
            ),
            BTreeMap::from([
                (session.clone(), "/work/session".into()),
                (worker.clone(), "/work/session".into()),
            ]),
            "a session-level anchor resolves its exact session row even when the current lifecycle carries a delegated worker"
        );
        assert_eq!(
            projects(
                &keys,
                vec![(
                    WorkspaceAnchor {
                        harness_id: ExtensionId::parse("harness.codex").unwrap(),
                        session_id: "shared".into(),
                        worker_id: Some("other".into()),
                        turn_id: Some("turn".into()),
                    },
                    Some("/work/other".into()),
                )]
            ),
            BTreeMap::new()
        );
        assert_eq!(
            projects(
                &keys,
                vec![
                    (
                        WorkspaceAnchor {
                            harness_id: ExtensionId::parse("harness.codex").unwrap(),
                            session_id: "shared".into(),
                            worker_id: Some("child".into()),
                            turn_id: Some("turn".into()),
                        },
                        Some("/work/child".into()),
                    ),
                    (
                        WorkspaceAnchor {
                            harness_id: ExtensionId::parse("harness.codex").unwrap(),
                            session_id: "shared".into(),
                            worker_id: None,
                            turn_id: None,
                        },
                        Some("/work/session".into()),
                    ),
                ]
            ),
            BTreeMap::from([(session, "/work/session".into())]),
            "a session anchor and a different worker anchor do not conflict on each other's owner"
        );
    }
}
