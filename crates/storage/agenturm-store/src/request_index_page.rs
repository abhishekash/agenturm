//! Snapshot-pinned pages over indexed and bridge-backed pending requests.

use std::collections::BTreeSet;

use agenturm_kernel::{ExtensionId, ReadSnapshot, native_review::NativeRequestKind};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::native_attention::{self, NativeAttentionKind, NativeAttentionQuery};
use crate::workspace_ledger::WorkspaceAnchor;
use crate::{Result, Store, StoreError, read_history_identity, retention};

const MAX_LIMIT: usize = 1_000;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequestQuery {
    pub source_id: Option<ExtensionId>,
    pub session_id: Option<String>,
    pub snapshot_id: Option<ReadSnapshot>,
    pub after: Option<RequestCursor>,
    pub limit: usize,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequestCursor {
    snapshot_id: ReadSnapshot,
    scope_digest: [u8; 32],
    last: RequestPageRow,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequestPage {
    pub pending: Vec<RequestPageRow>,
    pub snapshot_id: ReadSnapshot,
    pub next: Option<RequestCursor>,
    /// Some eligible bridge requests were outside the bridge read capacity.
    /// `next` pages through the known results only.
    pub partial: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RequestPageRow {
    pub owner: WorkspaceAnchor,
    pub event_id: String,
    pub revision: u32,
    pub timestamp: u64,
    pub kind: NativeRequestKind,
    pub reason: String,
}

type RequestOrder<'a> = (
    bool,
    u64,
    &'a str,
    &'a str,
    &'a str,
    u32,
    Option<&'a str>,
    Option<&'a str>,
    &'a str,
    &'a str,
);

impl RequestPageRow {
    fn order_key(&self) -> RequestOrder<'_> {
        (
            self.timestamp == 0,
            self.timestamp,
            self.owner.harness_id.as_str(),
            &self.owner.session_id,
            &self.event_id,
            self.revision,
            self.owner.turn_id.as_deref(),
            self.owner.worker_id.as_deref(),
            self.kind.as_str(),
            &self.reason,
        )
    }
}

impl Store {
    /// Returns `None` when this snapshot is not covered by a ready request index.
    pub fn query_pending_requests(
        &self,
        query: &RequestQuery,
        allowed_sources: Option<&BTreeSet<ExtensionId>>,
    ) -> Result<Option<RequestPage>> {
        if !(1..=MAX_LIMIT).contains(&query.limit)
            || query.session_id.as_ref().is_some_and(|id| {
                query.source_id.is_none()
                    || id.is_empty()
                    || id.len() > 512
                    || id.chars().any(char::is_control)
            })
            || query.source_id.as_ref().is_some_and(|source| {
                allowed_sources.is_some_and(|sources| !sources.contains(source))
            })
        {
            return Err(StoreError::Invalid(
                "invalid request read scope or page limit",
            ));
        }
        let transaction = self.connection.unchecked_transaction()?;
        let version: i64 =
            transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version < 32 {
            return Ok(None);
        }
        let cursor = query.after.as_ref();
        if cursor.is_some_and(|after| query.snapshot_id.is_some_and(|id| id != after.snapshot_id)) {
            return Err(StoreError::Invalid("request cursor snapshot mismatch"));
        }
        let (snapshot_id, watermark) = retention::resolve_read_snapshot(
            &transaction,
            query
                .snapshot_id
                .or_else(|| cursor.map(|after| after.snapshot_id)),
        )?;
        let (ready, ready_from): (bool, i64) = transaction.query_row(
            "SELECT ready, ready_from FROM agenturm_request_index_state WHERE singleton=1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if !ready || watermark < ready_from {
            return Ok(None);
        }
        // Bind the whole allowlist: even with a fixed target, changing the
        // permitted collectors changes the bridge results.
        let scope_digest: [u8; 32] = Sha256::digest(serde_json::to_vec(&(
            "agenturm.pending-requests/1",
            read_history_identity(&transaction)?,
            &query.source_id,
            &query.session_id,
            allowed_sources,
        ))?)
        .into();
        if cursor.is_some_and(|after| after.scope_digest != scope_digest) {
            return Err(StoreError::Invalid("request cursor scope mismatch"));
        }
        let mut pending = index_rows(&transaction, watermark, query, allowed_sources)?;
        let (bridge, partial) = native_attention::pending_oldest_in(
            &transaction,
            watermark,
            &NativeAttentionQuery {
                source_id: query.source_id.clone(),
                session_id: query.session_id.clone(),
                snapshot_id: Some(snapshot_id),
                limit: query.limit,
                include_receiver_clock: false,
            },
            allowed_sources,
        )?;
        for row in bridge {
            let (kind, reason) = match row.kind {
                NativeAttentionKind::ApprovalRequested => {
                    (NativeRequestKind::Approval, "native_approval_request")
                }
                NativeAttentionKind::ReplyRequested => {
                    (NativeRequestKind::UserInput, "native_user_input_request")
                }
                _ => {
                    return Err(StoreError::Invalid(
                        "unexpected pending bridge request kind",
                    ));
                }
            };
            pending.push(RequestPageRow {
                owner: WorkspaceAnchor {
                    harness_id: parse_source(&row.scope.source_id)?,
                    session_id: row.scope.session_id,
                    turn_id: Some(row.scope.turn_id),
                    worker_id: row.scope.worker_id,
                },
                event_id: row.event_id,
                revision: 0,
                timestamp: row.receipt_time_unix_ns,
                kind,
                reason: reason.into(),
            });
        }
        if let Some(after) = cursor {
            pending.retain(|row| row.order_key() > after.last.order_key());
        }
        pending.sort_unstable_by(|a, b| a.order_key().cmp(&b.order_key()));
        pending.dedup();
        let has_more = pending.len() > query.limit;
        pending.truncate(query.limit);
        let next = has_more.then(|| RequestCursor {
            snapshot_id,
            scope_digest,
            last: pending[pending.len() - 1].clone(),
        });
        Ok(Some(RequestPage {
            pending,
            snapshot_id,
            next,
            partial,
        }))
    }
}

fn parse_source(source: &str) -> Result<ExtensionId> {
    ExtensionId::parse(source).map_err(|_| StoreError::Invalid("invalid retained request source"))
}

fn index_rows(
    connection: &Connection,
    watermark: i64,
    query: &RequestQuery,
    allowed_sources: Option<&BTreeSet<ExtensionId>>,
) -> Result<Vec<RequestPageRow>> {
    let last = query.after.as_ref().map(|cursor| &cursor.last);
    let timestamp = last
        .map(|row| i64::try_from(row.timestamp))
        .transpose()
        .map_err(|_| StoreError::Invalid("invalid request cursor timestamp"))?;
    // Fetch the cursor prefix inclusively, since a nonidentical bridge row
    // can share it. At most one visible index row shares the prefix, so one
    // extra row beyond the normal lookahead suffices.
    let mut statement = connection.prepare_cached(
        "SELECT source_id,session_id,turn_id,worker_id,event_id,revision,observed_at_unix_ns,kind,reason
         FROM agenturm_request_index
         WHERE valid_from<=?1 AND (valid_until IS NULL OR valid_until>?1)
           AND (?2 IS NULL OR source_id=?2)
           AND (?3 IS NULL OR session_id=?3)
           AND (?4 IS NULL OR source_id IN (SELECT value FROM json_each(?4)))
           AND (?5 IS NULL OR ((observed_at_unix_ns=0),observed_at_unix_ns,source_id,session_id,event_id,revision)
                             >= (?11,?5,?6,?7,?8,?9))
         ORDER BY (observed_at_unix_ns=0),observed_at_unix_ns,source_id,session_id,event_id,revision
         LIMIT ?10",
    )?;
    let mut rows = statement.query(params![
        watermark,
        query.source_id.as_ref().map(ExtensionId::as_str),
        query.session_id,
        allowed_sources.map(serde_json::to_string).transpose()?,
        timestamp,
        last.map(|row| row.owner.harness_id.as_str()),
        last.map(|row| row.owner.session_id.as_str()),
        last.map(|row| row.event_id.as_str()),
        last.map(|row| row.revision),
        (query.limit + 2) as i64,
        last.map(|row| row.timestamp == 0),
    ])?;
    let mut pending = Vec::new();
    while let Some(row) = rows.next()? {
        let kind = match row.get::<_, String>(7)?.as_str() {
            "approval" => NativeRequestKind::Approval,
            "user_input" => NativeRequestKind::UserInput,
            _ => return Err(StoreError::Invalid("unexpected indexed request kind")),
        };
        pending.push(RequestPageRow {
            owner: WorkspaceAnchor {
                harness_id: parse_source(&row.get::<_, String>(0)?)?,
                session_id: row.get(1)?,
                turn_id: row.get(2)?,
                worker_id: row.get(3)?,
            },
            event_id: row.get(4)?,
            revision: row.get(5)?,
            timestamp: row.get(6)?,
            kind,
            reason: row.get(8)?,
        });
    }
    Ok(pending)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::{Observation, ObservationIdentity, ObservationKind, ObservationStore};

    fn source() -> ExtensionId {
        ExtensionId::parse("harness.fixture").unwrap()
    }

    fn pause(event: &str, turn: &str, timestamp: u64) -> Observation {
        let mut identity = ObservationIdentity::session("session");
        identity.turn_id = Some(turn.into());
        Observation {
            harness_id: source(),
            event_id: event.into(),
            revision: 0,
            identity,
            observed_at_unix_ns: timestamp,
            kind: ObservationKind::Lifecycle {
                state: "paused".into(),
                reason_code: Some("codex_approval_request".into()),
            },
        }
    }

    fn query(limit: usize) -> RequestQuery {
        RequestQuery {
            source_id: Some(source()),
            session_id: Some("session".into()),
            snapshot_id: None,
            after: None,
            limit,
        }
    }

    fn read(store: &Store, query: &RequestQuery) -> RequestPage {
        store.query_pending_requests(query, None).unwrap().unwrap()
    }

    #[test]
    fn requests_without_age_sort_after_dated_requests_even_across_pages() {
        let mut store = Store::open(":memory:").unwrap();
        store
            .commit(
                source().as_str(),
                None,
                "first",
                &[pause("unknown", "a", 0), pause("dated", "b", 20)],
            )
            .unwrap();
        let mut query = query(1);
        let first = read(&store, &query);
        assert_eq!(first.pending[0].event_id, "dated");
        query.after = first.next;
        let last = read(&store, &query);
        assert_eq!(last.pending[0].event_id, "unknown");
        assert!(last.next.is_none());
    }

    #[test]
    fn pages_all_201_rows_in_order_and_binds_scope() {
        let mut store = Store::open(":memory:").unwrap();
        let rows: Vec<_> = (0..201)
            .rev()
            .map(|n| pause(&format!("event-{n:03}"), &format!("turn-{n:03}"), 10))
            .collect();
        store
            .commit(source().as_str(), None, "first", &rows)
            .unwrap();
        let mut request = query(100);
        let first = read(&store, &request);
        assert_eq!(first.pending.len(), 100);
        request.after = first.next.clone();
        request = serde_json::from_value(serde_json::to_value(request).unwrap()).unwrap();
        let allowed = BTreeSet::from([source()]);
        assert!(matches!(
            store.query_pending_requests(&request, Some(&allowed)),
            Err(StoreError::Invalid("request cursor scope mismatch"))
        ));
        let changed = RequestQuery {
            session_id: None,
            ..request.clone()
        };
        assert!(matches!(
            store.query_pending_requests(&changed, None),
            Err(StoreError::Invalid("request cursor scope mismatch"))
        ));
        let second = read(&store, &request);
        assert_eq!(second.pending.len(), 100);
        request.after = second.next.clone();
        let last = read(&store, &request);
        assert_eq!(last.pending.len(), 1);
        assert!(last.next.is_none());
        assert!(!first.partial && !second.partial && !last.partial);
        assert_eq!(first.snapshot_id, last.snapshot_id);
        let ids: Vec<_> = first
            .pending
            .into_iter()
            .chain(second.pending)
            .chain(last.pending)
            .map(|row| row.event_id)
            .collect();
        assert_eq!(
            ids,
            (0..201)
                .map(|n| format!("event-{n:03}"))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn wait_survives_5001_unrelated_later_observations() {
        let mut store = Store::open(":memory:").unwrap();
        store
            .commit(source().as_str(), None, "wait", &[pause("wait", "turn", 1)])
            .unwrap();
        let mut previous = "wait".to_owned();
        for (batch, range) in [0..2000, 2000..4000, 4000..5001].into_iter().enumerate() {
            let rows: Vec<_> = range
                .map(|n| {
                    let mut row = pause(&format!("activity-{n}"), "turn", n + 2);
                    row.kind = ObservationKind::Activity {
                        category: "tool".into(),
                    };
                    row
                })
                .collect();
            let next = format!("batch-{batch}");
            store
                .commit(source().as_str(), Some(&previous), &next, &rows)
                .unwrap();
            previous = next;
        }
        let page = read(&store, &query(5));
        assert_eq!(page.pending.len(), 1);
        assert_eq!(page.pending[0].event_id, "wait");
        assert!(!page.partial);
    }

    #[test]
    fn pinned_before_write_and_expired_after_retention() {
        let mut store = Store::open(":memory:").unwrap();
        store
            .commit(
                source().as_str(),
                None,
                "first",
                &[pause("a", "turn-a", 10), pause("b", "turn-b", 20)],
            )
            .unwrap();
        let mut request = query(1);
        let first = read(&store, &request);
        assert_eq!(first.pending[0].event_id, "a");
        let mut correction = pause("b", "turn-b", 30);
        correction.revision = 1;
        store
            .commit(
                source().as_str(),
                Some("first"),
                "second",
                &[correction, pause("c", "turn-c", 5)],
            )
            .unwrap();
        let latest = read(&store, &request);
        assert_eq!(latest.pending[0].event_id, "c");
        let mismatched = RequestQuery {
            snapshot_id: Some(latest.snapshot_id),
            after: first.next.clone(),
            ..request.clone()
        };
        assert!(matches!(
            store.query_pending_requests(&mismatched, None),
            Err(StoreError::Invalid("request cursor snapshot mismatch"))
        ));
        request.after = first.next;
        let pinned = read(&store, &request);
        assert_eq!(pinned.snapshot_id, first.snapshot_id);
        assert_eq!(pinned.pending[0].event_id, "b");
        assert_eq!(pinned.pending[0].revision, 0);
        assert!(pinned.next.is_none());

        let transaction = store.connection.transaction().unwrap();
        retention::prune_in(&transaction, 11).unwrap();
        transaction.commit().unwrap();
        assert!(matches!(
            store.query_pending_requests(&request, None),
            Err(StoreError::ExpiredHistorySnapshot { .. })
        ));
    }

    #[test]
    fn cursor_is_stale_after_replacement() {
        let mut store = Store::open(":memory:").unwrap();
        store
            .commit(
                source().as_str(),
                None,
                "first",
                &[pause("a", "turn-a", 10), pause("b", "turn-b", 20)],
            )
            .unwrap();
        let mut request = query(1);
        request.after = read(&store, &request).next;
        assert!(request.after.is_some());
        retention::renew_read_incarnation(&store.connection).unwrap();
        assert!(matches!(
            store.query_pending_requests(&request, None),
            Err(StoreError::SnapshotReplaced)
        ));
    }

    #[test]
    fn falls_back_when_unfinished_or_snapshot_predates_coverage() {
        let mut store = Store::open(":memory:").unwrap();
        let old = read(&store, &query(1)).snapshot_id;
        store
            .commit(
                source().as_str(),
                None,
                "first",
                &[pause("a", "turn-a", 10)],
            )
            .unwrap();
        let head = retention::receipt_head(&store.connection).unwrap();
        store
            .connection
            .execute("UPDATE agenturm_request_index_state SET ready=0", [])
            .unwrap();
        assert!(
            store
                .query_pending_requests(&query(1), None)
                .unwrap()
                .is_none()
        );
        store
            .connection
            .execute(
                "UPDATE agenturm_request_index_state SET ready=1, ready_from=?1",
                [head],
            )
            .unwrap();
        let before_coverage = RequestQuery {
            snapshot_id: Some(old),
            ..query(1)
        };
        assert!(
            store
                .query_pending_requests(&before_coverage, None)
                .unwrap()
                .is_none()
        );
        assert_eq!(read(&store, &query(1)).pending.len(), 1);
        store
            .connection
            .pragma_update(None, "user_version", 30)
            .unwrap();
        assert!(
            store
                .query_pending_requests(&query(1), None)
                .unwrap()
                .is_none()
        );
    }
}
