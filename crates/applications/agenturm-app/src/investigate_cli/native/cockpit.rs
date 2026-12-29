//! Body-free cockpit results and explicit, grant-fenced source delivery.

use super::*;
use agenturm_ui::{
    InvestigationKind, InvestigationMatch, InvestigationPage, InvestigationRead, PromptDelivery,
    WorkResult,
};

const HISTORY_CHANGED: &str =
    "Investigation history changed. Reopen the cockpit and select fresh evidence.";
const SELECTED_HISTORY_CHANGED: &str =
    "Selected history changed. Return to Agents and refresh before searching again.";

fn bind_history(workspace: &Path, identity: Option<&str>) -> Result<String, String> {
    hash((
        "agenturm-investigation-cockpit/1",
        local_history(workspace)?,
        identity,
    ))
}

/// Mint only a body-free exact failed-command selector; reveal still needs
/// its live grant and the original retained/source proof.
pub(crate) fn finding_reference(
    row: &Observation,
    snapshot_id: ReadSnapshot,
    workspace: &Path,
    identity: Option<&str>,
) -> crate::findings::CommandReferenceOutcome {
    use crate::findings::CommandReferenceOutcome as Outcome;
    if !matches!(&row.kind, ObservationKind::Tool { category, result }
        if category == "shell" && matches!(result.as_str(), "failed" | "denied"))
        || !row.event_id.starts_with("codex:")
        || !row.event_id.ends_with(":tool")
    {
        return Outcome::Unsupported;
    }
    if row.identity.scope != agenturm_kernel::ObservationScope::Session
        || row.identity.worker_id.is_some()
    {
        return Outcome::Unsupported;
    }
    if row.identity.session_id.is_none()
        || row.identity.turn_id.is_none()
        || row.identity.operation_id.is_none()
    {
        return Outcome::Unavailable;
    }
    let Some(identity) = identity else {
        return Outcome::SourceUnavailable;
    };
    let history = match bind_history(workspace, Some(identity)) {
        Ok(history) => history,
        Err(_) => return Outcome::SourceUnavailable,
    };
    let Some(mut reference) = candidate(row, EvidenceKind::Command, &history, snapshot_id) else {
        return Outcome::Unavailable;
    };
    reference.version = 2;
    if !reference.valid() {
        return Outcome::SourceUnavailable;
    }
    match encoded(&reference) {
        Ok(reference) => Outcome::Available(reference),
        Err(_) => Outcome::SourceUnavailable,
    }
}

fn match_row(
    row: &Observation,
    position: ObservationPosition,
    label: &'static str,
    source_reference: Option<String>,
    action: Option<String>,
) -> InvestigationMatch {
    InvestigationMatch {
        position,
        session: row.identity.session_id.clone(),
        turn: row.identity.turn_id.clone(),
        worker: row.identity.worker_id.clone(),
        operation: row.identity.operation_id.clone(),
        label,
        action,
        source_reference,
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn failures(
    request: &InvestigationRead,
    store: &impl crate::HistoryReader,
    workspace: &Path,
) -> Result<WorkResult, String> {
    let identity = store.workspace_history_identity();
    validate_failure_history(request, identity.as_deref(), workspace)?;
    let history = bind_history(workspace, identity.as_deref())?;
    let private = identity.is_some() && store.allows_private_capture();
    let search = failures::FailureSearch::for_cockpit(request)?;
    let mut rows = Vec::new();
    let coverage = failures::scan(&search, store, &history, |candidate| {
        let reference = if private {
            candidate.encoded_reference(&history)?
        } else {
            None
        };
        rows.push(match_row(
            candidate.row,
            position(candidate.row, candidate.snapshot_id),
            candidate.label(),
            reference,
            match &candidate.row.kind {
                ObservationKind::Tool { category, .. }
                | ObservationKind::Check { category, .. } => Some(category.clone()),
                ObservationKind::McpCall {
                    server,
                    tool,
                    method,
                    ..
                } => Some(match (server, tool) {
                    (Some(server), Some(tool)) => format!("{server} / {tool}"),
                    _ => method.as_str().to_owned(),
                }),
                _ => None,
            },
        ));
        Ok(())
    })?;
    if request.selected_history.is_some() {
        validate_failure_history(
            request,
            store.workspace_history_identity().as_deref(),
            workspace,
        )?;
        if request.snapshot_id != Some(coverage.snapshot_id) {
            return Err(SELECTED_HISTORY_CHANGED.into());
        }
    }
    Ok(WorkResult::Investigation(Box::new(InvestigationPage {
        rows,
        history_identity: identity,
        snapshot_id: coverage.snapshot_id,
        inspected: coverage.inspected,
        verified: None,
        unavailable: 0,
        next_cursor: coverage.next_cursor,
        failure_mode: Some(coverage.mode),
    })))
}

fn validate_failure_history(
    request: &InvestigationRead,
    identity: Option<&str>,
    workspace: &Path,
) -> Result<(), String> {
    let history_matches =
        request.history_identity.is_none() || request.history_identity.as_deref() == identity;
    let Some(selection) = &request.selected_history else {
        return history_matches
            .then_some(())
            .ok_or_else(|| HISTORY_CHANGED.into());
    };
    if !history_matches {
        return Err(SELECTED_HISTORY_CHANGED.into());
    }
    // Persisted selections carry a durable history identity and a pinned
    // snapshot/incarnation, so live collector writes stay valid under that
    // fence and must not be rejected merely because the file changed.
    let persisted = request.history_identity.is_some()
        || request
            .snapshot_id
            .is_some_and(|snapshot| snapshot.incarnation().is_some());
    if let Some(file) = selection.local_file {
        let current = crate::roster_refresh::database_stamp(workspace)
            .and_then(crate::roster_refresh::DatabaseStamp::history_file_binding)
            .is_some_and(|current| {
                current.identity == file.identity
                    // Atomic replacement changes the file identity. Legacy
                    // archives have no persisted identity or incarnation to
                    // revalidate, so also require an unchanged file version
                    // (length + ctime) to catch a same-inode in-place rewrite;
                    // such archives cannot distinguish that rewrite from an
                    // ordinary live write.
                    && (persisted || current.version == file.version)
            });
        if !current {
            return Err(SELECTED_HISTORY_CHANGED.into());
        }
    } else if !persisted {
        return Err(
            "The reader cannot verify the selected history. Refresh Agents and try again.".into(),
        );
    }
    Ok(())
}

fn search(
    request: InvestigationRead,
    authority: &Authority<'_>,
    history: &str,
) -> Result<WorkResult, String> {
    let (kind, failed, label) = match request.kind {
        InvestigationKind::Instruction => (
            EvidenceKind::Instruction,
            false,
            "Verified instruction match",
        ),
        InvestigationKind::Path => (EvidenceKind::Path, false, "Verified path match"),
        InvestigationKind::Command => (EvidenceKind::Command, false, "Verified command match"),
        InvestigationKind::FailedCommand => (
            EvidenceKind::Command,
            true,
            "Confirmed failed command match",
        ),
        InvestigationKind::Failures => return Err("Choose a private investigation mode".into()),
    };
    validate_query(kind, &request.query)?;
    let selected = request
        .owner
        .ok_or("Select a session or turn before searching protected evidence")?;
    let snapshot_id = request.snapshot_id.ok_or(HISTORY_CHANGED)?;
    if !id(&selected.session)
        || selected.turn.as_deref().is_some_and(|turn| !id(turn))
        || selected
            .worker
            .as_deref()
            .is_some_and(|worker| !id(worker) || selected.turn.is_none())
    {
        return Err("Invalid investigation session, turn, or worker scope".into());
    }
    let source_id =
        ExtensionId::parse(&selected.source).map_err(|_| "Invalid investigation source")?;
    let cursor: Option<SearchCursor> = request.cursor.as_deref().map(token).transpose()?;
    if cursor
        .as_ref()
        .is_some_and(|cursor| cursor.version != 1 || cursor.before.harness_id != source_id.as_str())
    {
        return Err("Invalid investigation cursor".into());
    }
    let search = Search {
        kind,
        failed,
        query: request.query,
        scope: Scope {
            source_id,
            session_id: selected.session,
            turn_id: selected.turn,
            worker_id: selected.worker,
        },
        limit: COCKPIT_PAGE_LIMIT,
        cursor,
        snapshot_id: Some(snapshot_id),
    };
    let mut rows = Vec::new();
    let coverage = scan_search(&search, authority, history, |row, target, proof| {
        let exact = bind_verified_reference(target, &proof, failed);
        if !exact.valid() {
            return Err("Invalid verified investigation reference".into());
        }
        rows.push(match_row(
            row,
            exact.position.clone(),
            label,
            Some(encoded(&exact)?),
            None,
        ));
        Ok(())
    })?;
    Ok(WorkResult::Investigation(Box::new(InvestigationPage {
        rows,
        history_identity: request.history_identity,
        snapshot_id: coverage.snapshot_id,
        inspected: coverage.examined,
        verified: Some(coverage.verified),
        unavailable: coverage.unavailable,
        next_cursor: coverage.next,
        failure_mode: None,
    })))
}

fn reveal(
    raw: &str,
    mut delivery: PromptDelivery,
    authority: &Authority<'_>,
    history: &str,
) -> Result<WorkResult, String> {
    let reference: SourceReference = token(raw)?;
    if !reference.valid() {
        return Err("Invalid investigation source reference".into());
    }
    verify_reference(&reference, authority, history, |proof, _| {
        let text = match proof {
            Proven::Prompt(prompt) => prompt.text.clone(),
            Proven::Edit(edit) => match &edit.provider_detail {
                Some(detail) => serde_json::to_string_pretty(detail),
                None => serde_json::to_string_pretty(&edit.changes),
            }
            .map_err(|_| "Cannot format the verified path evidence")?,
            Proven::Command(command) => serde_json::to_string_pretty(&command.recorded_invocation)
                .map_err(|_| "Cannot format the verified command evidence")?,
        };
        serde_json::to_writer(&mut delivery, &text).map_err(|_| "Investigation display closed")?;
        delivery
            .flush()
            .map_err(|_| "Investigation display was not confirmed".to_owned())
    })?;
    Ok(WorkResult::Status(String::new()))
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn local(
    command: agenturm_ui::WorkCommand,
    db: &Path,
    writer: Option<&Store>,
    config: &(impl crate::content_preview::ContentSourceConfig + ?Sized),
) -> Result<WorkResult, String> {
    let resolver = crate::content_preview::source_resolver(config);
    let opened;
    let store = if let Some(writer) = writer {
        writer
    } else {
        (opened, _) = crate::content_preview::open_source_authority(db, config)?;
        &opened
    };
    store.verify_content_writer().map_err(|_| HISTORY_CHANGED)?;
    let identity = store.history_identity().map_err(|_| HISTORY_CHANGED)?;
    let registry = config.content_provider_registry();
    private_command(
        command,
        &Authority::Local(store, &resolver, &registry),
        db,
        &identity,
    )
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) fn broker(
    command: agenturm_ui::WorkCommand,
    store: &NativeStore,
    workspace: &Path,
) -> Result<WorkResult, String> {
    let identity = store
        .read_binding()
        .and_then(agenturm_storage_service::logical_read_identity)
        .ok_or(HISTORY_CHANGED)?;
    private_command(command, &Authority::Broker(store), workspace, identity)
}

fn private_command(
    command: agenturm_ui::WorkCommand,
    authority: &Authority<'_>,
    workspace: &Path,
    actual_identity: &str,
) -> Result<WorkResult, String> {
    let expected = match &command {
        agenturm_ui::WorkCommand::Investigate(request) => request.history_identity.as_deref(),
        agenturm_ui::WorkCommand::RevealInvestigation {
            history_identity, ..
        } => history_identity.as_deref(),
        _ => return Err("Unsupported private investigation request".into()),
    };
    if expected != Some(actual_identity) {
        return Err(HISTORY_CHANGED.into());
    }
    let history = bind_history(workspace, Some(actual_identity))?;
    match command {
        agenturm_ui::WorkCommand::Investigate(request) => search(*request, authority, &history),
        agenturm_ui::WorkCommand::RevealInvestigation {
            reference,
            delivery,
            ..
        } => reveal(&reference, delivery, authority, &history),
        _ => Err("Unsupported private investigation request".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::ObservationIdentity;
    use agenturm_ui::{SelectedHistory, WorkAnchor, WorkCommand};
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn private_search_and_metadata_references_cannot_rebind_to_a_replacement_history() {
        let directory = std::env::temp_dir().join(format!(
            "agenturm-investigate-history-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let original = directory.join("history.sqlite");
        let replacement = directory.join("replacement.sqlite");
        let mut original_writer = Store::open_collector(&original).unwrap();
        let mut replacement_writer = Store::open_collector(&replacement).unwrap();
        let source = ExtensionId::parse("harness.codex").unwrap();
        let mut identity = ObservationIdentity::session("shared-session");
        identity.turn_id = Some("turn".into());
        identity.operation_id = Some("call".into());
        let row = Observation {
            harness_id: source.clone(),
            event_id: "codex:shared-session:turn:call:tool".into(),
            identity,
            revision: 0,
            observed_at_unix_ns: 100,
            kind: ObservationKind::Tool {
                category: "shell".into(),
                result: "failed".into(),
            },
        };
        for writer in [&mut original_writer, &mut replacement_writer] {
            writer
                .commit(source.as_str(), None, "receipt", std::slice::from_ref(&row))
                .unwrap();
        }
        let original_identity = original_writer.history_identity().unwrap();
        let replacement_identity = replacement_writer.history_identity().unwrap();
        assert_ne!(original_identity, replacement_identity);
        let snapshot = |store: &Store| {
            store
                .query_observations(&ObservationQuery::latest(1))
                .unwrap()
                .snapshot_id
        };
        let selected = snapshot(&original_writer);
        assert_eq!(selected, snapshot(&replacement_writer));
        let request = |kind| InvestigationRead {
            kind,
            query: "fixture".into(),
            owner: Some(WorkAnchor {
                source: source.as_str().into(),
                session: "shared-session".into(),
                turn: None,
                worker: None,
            }),
            history_identity: Some(original_identity.clone()),
            snapshot_id: Some(selected),
            cursor: None,
            selected_history: None,
        };

        let open = |store: &Store| {
            local(
                WorkCommand::Investigate(Box::new(request(InvestigationKind::Instruction))),
                &original,
                Some(store),
                &directory.join("sources.json"),
            )
        };
        assert!(matches!(
            open(&original_writer),
            Ok(WorkResult::Investigation(_))
        ));
        assert!(matches!(open(&replacement_writer), Err(error) if error == HISTORY_CHANGED));
        let mut strict = request(InvestigationKind::Failures);
        strict.history_identity = None;
        strict.selected_history = Some(SelectedHistory { local_file: None });
        assert!(matches!(failures(&strict, &original_writer, &original),
            Err(error) if error.contains("cannot verify the selected history")));
        strict.selected_history = Some(SelectedHistory {
            local_file: crate::roster_refresh::database_stamp(&original)
                .and_then(crate::roster_refresh::DatabaseStamp::history_file_binding),
        });
        assert!(matches!(
            failures(&strict, &original_writer, &original),
            Ok(WorkResult::Investigation(_))
        ));
        drop(replacement_writer);
        std::fs::rename(&replacement, &original).unwrap();
        assert!(matches!(failures(&strict, &original_writer, &original),
            Err(error) if error == SELECTED_HISTORY_CHANGED));
        assert!(matches!(open(&original_writer), Err(error) if error == HISTORY_CHANGED));
        let WorkResult::Investigation(page) = failures(
            &request(InvestigationKind::Failures),
            &original_writer,
            &original,
        )
        .unwrap() else {
            panic!("expected cached failure metadata");
        };
        let reference: SourceReference =
            token(page.rows[0].source_reference.as_deref().unwrap()).unwrap();
        assert_eq!(reference.version, 2);
        assert_eq!(reference.position.snapshot_id, selected);
        assert_eq!(
            reference.history_sha256,
            bind_history(&original, Some(&original_identity)).unwrap()
        );
        assert_ne!(
            reference.history_sha256,
            bind_history(&original, Some(&replacement_identity)).unwrap()
        );
        drop(original_writer);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn persisted_selected_history_tolerates_live_writes_but_rejects_identity_change() {
        let directory = std::env::temp_dir().join(format!(
            "agenturm-persisted-in-place-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let original = directory.join("history.sqlite");
        let replacement = directory.join("replacement.sqlite");
        let mut original_writer = Store::open_collector(&original).unwrap();
        let mut replacement_writer = Store::open_collector(&replacement).unwrap();
        let source = ExtensionId::parse("harness.codex").unwrap();
        let mut identity = ObservationIdentity::session("shared-session");
        identity.turn_id = Some("turn".into());
        identity.operation_id = Some("call".into());
        let row = Observation {
            harness_id: source.clone(),
            event_id: "codex:shared-session:turn:call:tool".into(),
            identity,
            revision: 0,
            observed_at_unix_ns: 100,
            kind: ObservationKind::Tool {
                category: "shell".into(),
                result: "failed".into(),
            },
        };
        for writer in [&mut original_writer, &mut replacement_writer] {
            writer
                .commit(source.as_str(), None, "receipt", std::slice::from_ref(&row))
                .unwrap();
        }
        let original_identity = original_writer.history_identity().unwrap();
        let replacement_identity = replacement_writer.history_identity().unwrap();
        assert_ne!(original_identity, replacement_identity);
        let selected = original_writer
            .query_observations(&ObservationQuery::latest(1))
            .unwrap()
            .snapshot_id;
        let binding = crate::roster_refresh::database_stamp(&original)
            .and_then(crate::roster_refresh::DatabaseStamp::history_file_binding)
            .unwrap();
        let request = InvestigationRead {
            kind: InvestigationKind::Failures,
            query: String::new(),
            owner: Some(WorkAnchor {
                source: source.as_str().into(),
                session: "shared-session".into(),
                turn: None,
                worker: None,
            }),
            history_identity: Some(original_identity.clone()),
            snapshot_id: Some(selected),
            cursor: None,
            selected_history: Some(SelectedHistory {
                local_file: Some(binding),
            }),
        };
        assert!(matches!(
            failures(&request, &original_writer, &original),
            Ok(WorkResult::Investigation(_))
        ));

        let mut later = row.clone();
        later.event_id = "codex:shared-session:turn:call2:tool".into();
        original_writer
            .commit(
                source.as_str(),
                Some("receipt"),
                "later",
                std::slice::from_ref(&later),
            )
            .unwrap();
        drop(original_writer);
        let reader = Store::open_read_only(&original).unwrap();
        let after_live_write = crate::roster_refresh::database_stamp(&original)
            .and_then(crate::roster_refresh::DatabaseStamp::history_file_binding)
            .unwrap();
        assert_eq!(after_live_write.identity, binding.identity);
        assert_ne!(after_live_write.version, binding.version);
        assert_eq!(Store::history_identity(&reader).unwrap(), original_identity);
        assert!(
            matches!(
                failures(&request, &reader, &original),
                Ok(WorkResult::Investigation(_))
            ),
            "persisted selections stay valid under live writes"
        );

        drop(reader);
        drop(replacement_writer);
        std::fs::copy(&replacement, &original).unwrap();
        let reader = Store::open_read_only(&original).unwrap();
        assert_eq!(
            Store::history_identity(&reader).unwrap(),
            replacement_identity
        );
        assert!(matches!(
            failures(&request, &reader, &original),
            Err(error) if error == SELECTED_HISTORY_CHANGED
        ));
        drop(reader);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn legacy_selected_history_rejects_an_in_place_overwrite() {
        let directory = std::env::temp_dir().join(format!(
            "agenturm-legacy-in-place-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let original = directory.join("history.sqlite");
        let replacement = directory.join("replacement.sqlite");
        let mut original_writer = Store::open_collector(&original).unwrap();
        let mut replacement_writer = Store::open_collector(&replacement).unwrap();
        let source = ExtensionId::parse("harness.codex").unwrap();
        let mut identity = ObservationIdentity::session("shared-session");
        identity.turn_id = Some("turn".into());
        identity.operation_id = Some("call".into());
        let row = Observation {
            harness_id: source.clone(),
            event_id: "codex:shared-session:turn:call:tool".into(),
            identity,
            revision: 0,
            observed_at_unix_ns: 100,
            kind: ObservationKind::Tool {
                category: "shell".into(),
                result: "failed".into(),
            },
        };
        for writer in [&mut original_writer, &mut replacement_writer] {
            writer
                .commit(source.as_str(), None, "receipt", std::slice::from_ref(&row))
                .unwrap();
        }
        let selected = original_writer
            .query_observations(&ObservationQuery::latest(1))
            .unwrap()
            .snapshot_id;
        let request = InvestigationRead {
            kind: InvestigationKind::Failures,
            query: String::new(),
            owner: Some(WorkAnchor {
                source: source.as_str().into(),
                session: "shared-session".into(),
                turn: None,
                worker: None,
            }),
            history_identity: None,
            snapshot_id: Some(selected),
            cursor: None,
            selected_history: Some(SelectedHistory {
                local_file: crate::roster_refresh::database_stamp(&original)
                    .and_then(crate::roster_refresh::DatabaseStamp::history_file_binding),
            }),
        };
        assert!(matches!(
            failures(&request, &original_writer, &original),
            Ok(WorkResult::Investigation(_))
        ));

        drop(replacement_writer);
        std::fs::copy(&replacement, &original).unwrap();
        let mut overwritten = std::fs::OpenOptions::new()
            .append(true)
            .open(&original)
            .unwrap();
        std::io::Write::write_all(&mut overwritten, b"x").unwrap();
        drop(overwritten);
        assert!(matches!(
            failures(&request, &original_writer, &original),
            Err(error) if error == SELECTED_HISTORY_CHANGED
        ));
        drop(original_writer);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn command_reference_structural_rejections_are_unavailable_not_not_captured() {
        use crate::findings::CommandReferenceOutcome;
        let mut identity = ObservationIdentity::session("session");
        identity.turn_id = Some("turn".into());
        let row = Observation {
            harness_id: ExtensionId::parse("harness.codex.fixture").unwrap(),
            event_id: "codex:record:1:tool".into(),
            revision: 0,
            identity,
            observed_at_unix_ns: 1,
            kind: ObservationKind::Tool {
                category: "shell".into(),
                result: "failed".into(),
            },
        };
        assert_eq!(
            finding_reference(&row, 0.into(), Path::new("unused"), Some("history")),
            CommandReferenceOutcome::Unavailable
        );
        let mut worker_row = row.clone();
        worker_row.identity.operation_id = Some("operation".into());
        worker_row.identity.worker_id = Some("worker".into());
        assert_eq!(
            finding_reference(&worker_row, 0.into(), Path::new("unused"), Some("history")),
            CommandReferenceOutcome::Unsupported
        );
    }
}
