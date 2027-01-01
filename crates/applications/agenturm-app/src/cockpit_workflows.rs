use agenturm_kernel::native_review::NativeRequestKind;
use agenturm_kernel::{ExtensionId, Observation, ObservationQuery, ReadSnapshot};
use agenturm_store::request_projection::{self, event_position};
use agenturm_store::{
    ReviewKey, ReviewVersion as StoredReviewVersion, Store, TaskBriefUpdate, TaskDecisionInput,
    TaskDecisionKind, WorkspaceAnchor, WorkspaceLedger,
};
use agenturm_ui::{
    HandoffEntry, PromptEntry, RecordedSession, RequestActions, RequestEntry, RequestProof,
    ReviewNoteEntry, ReviewVersion, TaskDecisionEntry, TaskEntry, WorkAnchor, WorkCommand,
    WorkResult,
};
use std::io::Write;
use std::path::{Path, PathBuf};

mod request_status;

const WORK_PAGE_SIZE: usize = 100;
const WORKFLOW_EVIDENCE_LIMIT: usize = 5000;
const MAX_REQUESTS: usize = 200;

fn review_notes(
    store: &impl super::HistoryReader,
    db: &Path,
    session: RecordedSession,
    note: Option<&str>,
) -> Result<WorkResult, String> {
    verify_review_snapshot(store, &session)?;
    let key = ReviewKey {
        harness_id: ExtensionId::parse(&session.harness_id).map_err(|error| error.to_string())?,
        session_id: session.session_id.clone(),
    };
    let ledger = store.review_ledger(db, &session)?;
    if let Some(note) = note {
        let version = StoredReviewVersion {
            receipt_sequence: session.review_version.receipt_sequence,
            retained_observations: session.review_version.retained_observations,
            read_incarnation: session.snapshot_id.incarnation(),
        };
        ledger
            .save_decision_note(&key, version, session.snapshot_id, note)
            .map_err(|error| format!("Save review decision failed: {error}"))?;
    }
    let items = ledger
        .decision_notes(&key)
        .map_err(|error| format!("Read review decisions failed: {error}"))?
        .into_iter()
        .map(|item| ReviewNoteEntry {
            version: ReviewVersion {
                receipt_sequence: item.version.receipt_sequence,
                retained_observations: item.version.retained_observations,
            },
            read_incarnation: item.version.read_incarnation,
            note: item.note,
        })
        .collect();
    Ok(WorkResult::ReviewNotes { session, items })
}

pub(super) fn verify_review_snapshot(
    store: &impl super::HistoryReader,
    session: &RecordedSession,
) -> Result<(), String> {
    if session.history_identity != store.workspace_history_identity() {
        return Err("The selected Review belongs to a different history".into());
    }
    let page = store
        .query_observations(&ObservationQuery {
            harness_id: Some(session.harness_id.clone()),
            session_id: Some(session.session_id.clone()),
            snapshot_id: Some(session.snapshot_id),
            ..ObservationQuery::latest(1)
        })
        .map_err(|error| format!("Read review evidence failed: {error}"))?;
    if page.observations.is_empty() {
        return Err("The selected review evidence is unavailable".into());
    }
    Ok(())
}

pub(super) fn execute(
    store: &impl super::HistoryReader,
    db: &Path,
    command: WorkCommand,
    sources: Option<&super::discovery::SourceAuthority>,
    stop: &std::sync::atomic::AtomicBool,
) -> Result<WorkResult, String> {
    match command {
        WorkCommand::HostNow => crate::cockpit_host::host_now(store),
        WorkCommand::ExportView {
            document,
            directory,
        } => crate::view_export::export(&document, &directory),
        WorkCommand::Evaluations(request) => crate::eval_import::workspace_evals(store, *request),
        WorkCommand::InvestigationTurns {
            owner,
            snapshot_id,
            history_identity,
            selected_history,
            before,
        } => crate::investigate_cli::worker_turns::read(
            store,
            owner,
            snapshot_id,
            history_identity,
            selected_history,
            before,
            db,
        ),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        WorkCommand::Investigate(request) if !request.kind.is_private() => {
            crate::investigate_cli::cockpit::failures(&request, store, db)
        }
        WorkCommand::HostHistory(before) => store
            .query_host_history(&ObservationQuery {
                snapshot_id: before.as_ref().map(|position| position.snapshot_id),
                before,
                ..ObservationQuery::latest(agenturm_store::MAX_HOST_HISTORY_PAGE)
            })
            .map(WorkResult::HostHistory),
        WorkCommand::ReviewNotes(session) => review_notes(store, db, session, None),
        WorkCommand::SaveReviewNote { session, note } => {
            review_notes(store, db, session, Some(&note))
        }
        WorkCommand::ReviewReceipt(request) => {
            let text = crate::review_receipt_for_scope(
                store,
                db,
                &request.query,
                request.format.as_str(),
                request.directory.as_deref(),
            )?;
            let mut scope = match (&request.query.anchor.worker, &request.query.anchor.turn) {
                (Some(_), Some(_)) => "Selected worker turn",
                (None, Some(_)) => "Selected turn",
                (Some(_), None) => "Selected worker",
                (None, None) => "Selected session",
            }
            .to_owned();
            if let Some(directory) = &request.directory {
                scope.push_str(&format!(" / exported to {directory}"));
            } else {
                scope.push_str(" / loaded review evidence");
            }
            Ok(WorkResult::ReviewDocument {
                title: "Review receipt".into(),
                text,
                scope,
            })
        }
        WorkCommand::ReviewExcerpts(query) => {
            let text = crate::review_receipt_for_scope(store, db, &query, "json", None)?;
            let value: serde_json::Value =
                serde_json::from_str(&text).map_err(|_| "Cannot read the review excerpt index")?;
            let items = value["excerpts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| {
                    Some(agenturm_ui::ReviewExcerpt {
                        kind: item["kind"].as_str()?.to_owned(),
                        label: item["label"].as_str()?.to_owned(),
                        source: item["source"].as_str()?.to_owned(),
                    })
                })
                .collect();
            Ok(WorkResult::ReviewExcerpts {
                anchor: query.anchor,
                items,
            })
        }
        WorkCommand::DraftReviewTask {
            anchor,
            title,
            note,
        } => Ok(WorkResult::TaskDraft {
            id: None,
            revision: None,
            anchor: Some(anchor),
            title,
            note,
        }),
        WorkCommand::Tasks(before) => tasks(&store.workspace_ledger(db)?, before),
        WorkCommand::Handoffs(before) => handoffs(&store.workspace_ledger(db)?, before),
        WorkCommand::SaveTask {
            id,
            revision,
            anchor,
            title,
            note,
        } => {
            let ledger = store.workspace_ledger(db)?;
            if let Some(id) = id {
                if ledger
                    .update_task_fields(id, Some(&title), Some(&note), None, revision)
                    .map_err(string)?
                    .is_none()
                {
                    return Err("That task is no longer available".into());
                }
            } else {
                let anchor = anchor.map(to_store).transpose()?;
                ledger
                    .create_task(anchor.as_ref(), &title, &note)
                    .map_err(string)?;
            }
            tasks(&ledger, None)
        }
        WorkCommand::CompleteTask {
            id,
            revision,
            completed,
        } => {
            let ledger = store.workspace_ledger(db)?;
            if ledger
                .set_task_completed_if_current(id, completed, Some(revision))
                .map_err(string)?
                .is_none()
            {
                return Err("That task is no longer available".into());
            }
            tasks(&ledger, None)
        }
        WorkCommand::SaveHandoff { id, from, to, note } => {
            let ledger = store.workspace_ledger(db)?;
            if let Some(id) = id {
                if !ledger.update_handoff(id, &note).map_err(string)? {
                    return Err("That handoff is no longer available".into());
                }
            } else {
                ledger
                    .create_handoff(&to_store(from)?, &to_store(to)?, &note)
                    .map_err(string)?;
            }
            handoffs(&ledger, None)
        }
        WorkCommand::TaskLinks(id) => task_links(&store.workspace_ledger(db)?, id),
        WorkCommand::TaskBrief(id) => task_brief(&store.workspace_ledger(db)?, id),
        WorkCommand::SaveTaskBrief {
            id,
            expected_revision,
            intent,
            acceptance_criteria,
            constraints,
            open_questions,
            next_action,
        } => {
            let ledger = store.workspace_ledger(db)?;
            ledger
                .update_task_brief(
                    id,
                    &TaskBriefUpdate {
                        intent: Some(intent),
                        acceptance_criteria: Some(acceptance_criteria),
                        constraints: Some(constraints),
                        open_questions: Some(open_questions),
                        next_action: Some(next_action),
                    },
                    expected_revision,
                )
                .map_err(string)?
                .ok_or("That task is no longer available")?;
            task_brief(&ledger, id)
        }
        WorkCommand::TaskDecisions(id) => task_decisions(&store.workspace_ledger(db)?, id),
        WorkCommand::AddTaskDecision {
            id,
            expected_revision,
            kind,
            text,
            rationale,
            scope,
            supersedes_id,
        } => {
            let ledger = store.workspace_ledger(db)?;
            let kind = match kind.as_str() {
                "accepted" => TaskDecisionKind::Accepted,
                "rejected" => TaskDecisionKind::Rejected,
                _ => return Err("Choose accepted or rejected".into()),
            };
            ledger
                .add_task_decision(
                    id,
                    &TaskDecisionInput {
                        kind,
                        text,
                        rationale,
                        scope,
                        supersedes_id,
                    },
                    expected_revision,
                )
                .map_err(string)?
                .ok_or("That task is no longer available")?;
            task_decisions(&ledger, id)
        }
        WorkCommand::PreviewHandoff { id, format } => {
            if !matches!(format.as_str(), "markdown" | "html") {
                return Err("Choose Markdown or HTML for a saved handoff".into());
            }
            let ledger = store.workspace_ledger(db)?;
            let handoff = saved_handoff(&ledger, id)?;
            let html = format == "html";
            let text = super::handoff_export::render_saved(&handoff, html);
            let from = from_store(handoff.from.clone());
            let to = from_store(handoff.to.clone());
            let projects = handoff_project_fallbacks(&ledger);
            let from_project = projects
                .get(&(
                    from.source.clone(),
                    from.session.clone(),
                    from.worker.clone(),
                ))
                .cloned();
            let to_project = projects
                .get(&(to.source.clone(), to.session.clone(), to.worker.clone()))
                .cloned();
            Ok(WorkResult::HandoffPreview {
                id,
                format,
                text,
                from,
                from_project,
                to,
                to_project,
            })
        }
        WorkCommand::ExportHandoffAs { id, directory } => {
            let ledger = store.workspace_ledger(db)?;
            let handoff = saved_handoff(&ledger, id)?;
            let destination = super::handoff_export::export_documents(
                Path::new(&directory),
                &[
                    (
                        "handoff.md",
                        &super::handoff_export::render_saved(&handoff, false),
                    ),
                    (
                        "handoff.html",
                        &super::handoff_export::render_saved(&handoff, true),
                    ),
                ],
            )
            .map_err(string)?;
            Ok(WorkResult::Status(format!(
                "Saved Markdown and HTML to {}",
                destination.display()
            )))
        }
        WorkCommand::LinkTask { id, anchor } => {
            let ledger = store.workspace_ledger(db)?;
            ledger.link_task(id, &to_store(anchor)?).map_err(string)?;
            task_links(&ledger, id)
        }
        WorkCommand::UnlinkTask { id, anchor } => {
            let ledger = store.workspace_ledger(db)?;
            ledger.unlink_task(id, &to_store(anchor)?).map_err(string)?;
            task_links(&ledger, id)
        }
        WorkCommand::TaskWorkspace(id) => task_workspace(&store.workspace_ledger(db)?, id),
        WorkCommand::CaptureWorkspace { id, directory } => {
            let ledger = store.workspace_ledger(db)?;
            let captured = super::task_git::capture(Path::new(&directory))?;
            if !ledger
                .save_task_workspace_snapshot(id, &captured)
                .map_err(string)?
            {
                return Err("That task is no longer available".into());
            }
            task_workspace(&ledger, id)
        }
        WorkCommand::DeleteTask(id) => {
            let ledger = store.workspace_ledger(db)?;
            ledger.delete_task(id).map_err(string)?;
            tasks(&ledger, None)
        }
        WorkCommand::DeleteHandoff(id) => {
            let ledger = store.workspace_ledger(db)?;
            ledger.delete_handoff(id).map_err(string)?;
            handoffs(&ledger, None)
        }
        WorkCommand::ExportHandoff(id) => {
            let upper = id.checked_add(1).ok_or("Invalid handoff ID")?;
            let entry = store
                .workspace_ledger(db)?
                .list_handoffs(1, Some(upper))
                .map_err(string)?
                .items
                .into_iter()
                .next()
                .filter(|row| row.id == id)
                .ok_or("That handoff is no longer available")?;
            let destination = super::handoff_export::export(db, &entry)?;
            Ok(WorkResult::Status(format!(
                "Saved Markdown and HTML to {}",
                destination.display()
            )))
        }
        WorkCommand::Workflow => workflow(store, db),
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        WorkCommand::WorkflowSettings => {
            let (policy, authority) = crate::attention::workflow_settings(store, db)?;
            Ok(WorkResult::WorkflowSettings {
                policy: Box::new(policy),
                authority,
            })
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        WorkCommand::ChangeWorkflowSettings {
            authority,
            expected_revision,
            change,
        } => {
            let (policy, authority) = crate::attention::change_workflow_settings(
                store,
                db,
                &authority,
                expected_revision,
                change,
            )?;
            Ok(WorkResult::WorkflowSettings {
                policy: Box::new(policy),
                authority,
            })
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        WorkCommand::RetryWorkflow {
            authority,
            expected_revision,
            key,
            expected_attempt,
        } => {
            let state = crate::attention::retry_workflow_delivery(
                store,
                db,
                &authority,
                expected_revision,
                key,
                expected_attempt,
                stop,
            )?;
            Ok(WorkResult::WorkflowDeliveryUpdated(
                agenturm_kernel::workflow_notifications::WorkflowDelivery {
                    authority,
                    key,
                    policy_revision: expected_revision,
                    attempt: expected_attempt
                        .checked_add(1)
                        .ok_or("Invalid delivery attempt")?,
                    state,
                },
            ))
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        WorkCommand::WorkflowAlerts => {
            let (policy, _) = crate::attention::workflow_settings(store, db)?;
            let (page, deliveries) = if policy.thresholds == Default::default() {
                (
                    crate::workflow_alerts::load(store, &policy.thresholds)?,
                    Vec::new(),
                )
            } else {
                crate::attention::workflow_alert_deliveries(store, db)?
            };
            Ok(WorkResult::WorkflowAlerts(Box::new(
                agenturm_ui::WorkflowAlertInbox { page, deliveries },
            )))
        }
        WorkCommand::SessionAttention(session) => session_attention(store, db, session),
        WorkCommand::Seen(item) => mark_seen(store, db, item),
        WorkCommand::RequestStatus(request) => Ok(request_status::read(store, db, request, stop)),
        WorkCommand::RequestActions(request) => {
            let actions = verified_route(store, db, &request, sources)
                .map_or_else(|_| RequestActions::default(), |route| route.actions());
            Ok(WorkResult::RequestActions { request, actions })
        }
        WorkCommand::WorkflowResume(item) => {
            let runtime = verified_route(store, db, &item, sources)?
                .resume_runtime()
                .ok_or("This provider does not have a supported native resume command")?;
            Ok(WorkResult::WorkflowResume(Box::new(
                agenturm_ui::WorkflowResume {
                    request: item,
                    runtime,
                },
            )))
        }
        WorkCommand::Locate(item) => verified_route(store, db, &item, sources)?
            .locate()
            .map(WorkResult::Status),
        command => match crate::storage_workflows::execute(db, &command) {
            Some(result) => Ok(result),
            None => execute_prompt(db, None, command),
        },
    }
}

fn workflow(store: &impl super::HistoryReader, db: &Path) -> Result<WorkResult, String> {
    let (items, partial) = pending_requests_with_seen(store, &store.workspace_ledger(db)?)?;
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let deliveries = crate::attention::workflow_deliveries(store, db, &items).unwrap_or_default();
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let deliveries = Vec::new();
    Ok(WorkResult::Workflow {
        items,
        partial,
        deliveries,
    })
}

pub(super) fn is_prompt_command(command: &WorkCommand) -> bool {
    matches!(
        command,
        WorkCommand::Prompts(_)
            | WorkCommand::PromptPage { .. }
            | WorkCommand::RevealPrompt(_, _)
            | WorkCommand::Conversation { .. }
            | WorkCommand::RevealReply(_, _)
            | WorkCommand::SetAssistantReplyGrant { .. }
            | WorkCommand::RevealOperation(_, _)
            | WorkCommand::RevealReviewEdit(_, _)
            | WorkCommand::RevealChangeDiff { .. }
            | WorkCommand::RevealTelemetry(_, _)
            | WorkCommand::RevealTelemetryLog(_, _)
            | WorkCommand::RevealEvalDetail(_, _)
            | WorkCommand::RevealFailedEvalFinding { .. }
            | WorkCommand::RevealInvestigation { .. }
    ) || matches!(command, WorkCommand::Investigate(request) if request.kind.is_private())
}

fn saved_handoff(
    ledger: &WorkspaceLedger,
    id: u64,
) -> Result<agenturm_store::SavedHandoff, String> {
    let upper = id.checked_add(1).ok_or("Invalid handoff ID")?;
    ledger
        .list_handoffs(1, Some(upper))
        .map_err(string)?
        .items
        .into_iter()
        .next()
        .filter(|row| row.id == id)
        .ok_or_else(|| "That handoff is no longer available".into())
}

fn conversation_page_unavailable(
    anchor: WorkAnchor,
    snapshot_id: ReadSnapshot,
    history_identity: Option<String>,
    request_generation: u64,
    reason: String,
) -> agenturm_ui::ConversationPage {
    agenturm_ui::ConversationPage {
        anchor,
        snapshot_id,
        request_generation,
        history_identity,
        access: None,
        request: None,
        latest_instruction: None,
        pending_question: None,
        reply: None,
        reply_entry: None,
        truncated: false,
        notice: Some(reason),
    }
}

fn conversation_page(
    db: &Path,
    writer: Option<&Store>,
    anchor: WorkAnchor,
    snapshot_id: ReadSnapshot,
    history_identity: Option<String>,
    request_generation: u64,
    config: Result<&dyn super::content_preview::ContentSourceConfig, String>,
) -> Result<WorkResult, String> {
    let config = match config {
        Ok(config) => config,
        Err(error) => {
            return Ok(WorkResult::Conversation(Box::new(
                conversation_page_unavailable(
                    anchor,
                    snapshot_id,
                    history_identity,
                    request_generation,
                    error,
                ),
            )));
        }
    };
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let source = match ExtensionId::parse(&anchor.source) {
            Ok(source) => source,
            Err(_) => {
                return Ok(WorkResult::Conversation(Box::new(
                    conversation_page_unavailable(
                        anchor,
                        snapshot_id,
                        history_identity,
                        request_generation,
                        "The selected conversation source is invalid".into(),
                    ),
                )));
            }
        };
        let scope = super::content_preview::conversation::ConversationScope {
            source_id: source,
            session_id: anchor.session.clone(),
            worker_id: anchor.worker.clone(),
            turn_id: anchor.turn.clone(),
        };
        match super::content_preview::load_conversation_overview(
            db,
            config,
            scope,
            snapshot_id,
            history_identity.as_deref(),
            writer,
            None,
        ) {
            Ok(overview) => Ok(WorkResult::Conversation(Box::new(
                convert_conversation_overview(
                    anchor,
                    snapshot_id,
                    history_identity,
                    request_generation,
                    overview,
                ),
            ))),
            Err(error) => Ok(WorkResult::Conversation(Box::new(
                conversation_page_unavailable(
                    anchor,
                    snapshot_id,
                    history_identity,
                    request_generation,
                    error,
                ),
            ))),
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (db, writer, config);
        Ok(WorkResult::Conversation(Box::new(
            conversation_page_unavailable(
                anchor,
                snapshot_id,
                history_identity,
                request_generation,
                "Conversation excerpts require Linux or macOS".into(),
            ),
        )))
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn convert_conversation_overview(
    anchor: WorkAnchor,
    snapshot_id: ReadSnapshot,
    history_identity: Option<String>,
    request_generation: u64,
    overview: super::content_preview::ConversationOverview,
) -> agenturm_ui::ConversationPage {
    use super::content_preview::{ConversationExcerpt, ConversationPartFailure, conversation};
    use agenturm_ui::{
        ConversationPage, ConversationPart, ConversationPartKind, ConversationPartState,
        ReplyEntry, ReplyFinality,
    };

    let failure_state = |failure: &ConversationPartFailure| match failure {
        ConversationPartFailure::PermissionRequired(reason) => {
            ConversationPartState::PermissionRequired(reason.clone())
        }
        ConversationPartFailure::Denied(reason) => ConversationPartState::Denied(reason.clone()),
        ConversationPartFailure::Unavailable(reason) => {
            ConversationPartState::Unavailable(reason.clone())
        }
        ConversationPartFailure::Stale(reason) => ConversationPartState::Stale(reason.clone()),
    };
    let finality = |value: conversation::ReplyFinality| match value {
        conversation::ReplyFinality::Complete => ReplyFinality::Complete,
        conversation::ReplyFinality::Latest => ReplyFinality::Latest,
    };
    let part = |kind: ConversationPartKind,
                message: &conversation::ConversationMessageRef,
                excerpt: Option<&ConversationExcerpt>,
                failure: Option<&ConversationPartFailure>,
                reply_finality: Option<ReplyFinality>| {
        let (state, excerpt) = match (excerpt, failure) {
            (Some(excerpt), _) => (ConversationPartState::Available, Some(excerpt.text.clone())),
            (None, Some(failure)) => (failure_state(failure), None),
            (None, None) => (
                ConversationPartState::Unavailable("No verified excerpt is available".into()),
                None,
            ),
        };
        ConversationPart {
            kind,
            event_id: message.event_id.clone(),
            revision: message.revision,
            turn_id: message.turn_id.clone(),
            timestamp: message.observed_at_unix_ns,
            finality: reply_finality,
            excerpt,
            state,
        }
    };

    let selection = &overview.selection;
    let source_id = overview.scope.source_id.as_str().to_owned();
    let access_info = &overview.access;
    let grant_hint = if access_info.can_grant {
        format!(
            "agenturm content grant --kind {} --source-id {} --config <sources.json> --db <history.sqlite>",
            access_info.content_kind, source_id
        )
    } else {
        String::new()
    };
    let access = agenturm_ui::ConversationAccess {
        source_id: source_id.clone(),
        content_kind: access_info.content_kind.clone(),
        source_label: access_info.source_label.clone(),
        permits: access_info.permits.clone(),
        revoke_hint: access_info.revoke_hint.clone(),
        grant_hint,
        can_grant: access_info.can_grant,
        granted: access_info.granted,
    };
    let request = selection.original_request.as_ref().map(|message| {
        part(
            ConversationPartKind::Request,
            message,
            overview.request.as_ref(),
            overview.request_failure.as_ref(),
            None,
        )
    });
    let latest_instruction = selection.latest_instruction.as_ref().map(|message| {
        part(
            ConversationPartKind::LatestInstruction,
            message,
            overview.latest_instruction.as_ref(),
            overview.latest_instruction_failure.as_ref(),
            None,
        )
    });
    let pending_question = selection.pending_question.as_ref().map(|message| {
        part(
            ConversationPartKind::PendingQuestion,
            message,
            overview.pending_question.as_ref(),
            overview.pending_question_failure.as_ref(),
            None,
        )
    });
    let reply_finality = overview.reply_finality.map(finality);
    let reply = selection.reply.as_ref().map(|reply| {
        part(
            ConversationPartKind::Reply,
            &reply.message,
            overview.reply.as_ref(),
            overview.reply_failure.as_ref(),
            reply_finality,
        )
    });
    let reply_entry = if reply.as_ref().is_some_and(|reply| {
        reply.state == ConversationPartState::Available && reply.excerpt.is_some()
    }) {
        selection
            .reply
            .as_ref()
            .zip(reply_finality)
            .map(|(reply, finality)| {
                let mut reply_anchor = anchor.clone();
                reply_anchor.turn = Some(reply.message.turn_id.clone());
                ReplyEntry {
                    anchor: reply_anchor,
                    event_id: reply.message.event_id.clone(),
                    revision: reply.message.revision,
                    timestamp: reply.message.observed_at_unix_ns,
                    snapshot_id: overview
                        .reply_identity
                        .as_ref()
                        .and_then(|identity| identity.snapshot_id),
                    history_identity: overview
                        .reply_identity
                        .as_ref()
                        .and_then(|identity| identity.history_identity.clone())
                        .or_else(|| history_identity.clone()),
                    finality,
                }
            })
    } else {
        None
    };
    ConversationPage {
        anchor,
        snapshot_id,
        request_generation,
        history_identity,
        access: Some(access),
        request,
        latest_instruction,
        pending_question,
        reply,
        reply_entry,
        truncated: overview.truncated,
        notice: overview.notice,
    }
}

fn prompt_history_page(
    db: &Path,
    writer: Option<&Store>,
    owner: WorkAnchor,
    before: Option<agenturm_ui::PromptHistoryCursor>,
    config: Result<&dyn super::content_preview::ContentSourceConfig, String>,
) -> Result<WorkResult, String> {
    Ok(prompt_history_with(owner, before, |owner, cursor| {
        let config = config.map_err(crate::prompt_history::PromptHistoryError::Unavailable)?;
        let source = ExtensionId::parse(&owner.source)
            .map_err(|_| crate::prompt_history::PromptHistoryError::MissingIdentity)?;
        crate::prompt_history::load_page(
            db,
            config,
            crate::prompt_history::PromptReadScope {
                source: &source,
                session: &owner.session,
                worker: owner.worker.as_deref(),
                turn: owner.turn.as_deref(),
            },
            cursor,
            crate::prompt_history::DEFAULT_PROMPT_PAGE,
            writer,
        )
    }))
}

/// Shared local/broker page policy. Each reader supplies verified references;
/// scope and cursor proofs stay identical.
pub(super) fn prompt_history_with(
    owner: WorkAnchor,
    before: Option<agenturm_ui::PromptHistoryCursor>,
    read: impl FnOnce(
        &WorkAnchor,
        Option<&crate::prompt_history::PromptCursor>,
    ) -> Result<
        crate::prompt_history::PromptPage,
        crate::prompt_history::PromptHistoryError,
    >,
) -> WorkResult {
    use agenturm_ui::{PromptAvailability as Availability, PromptHistoryPage};
    let mut result = PromptHistoryPage {
        anchor: owner.clone(),
        entries: Vec::new(),
        retained: 0,
        retained_cap: agenturm_store::MAX_PROMPT_REFERENCES,
        limited: false,
        older: None,
        availability: Availability::Available,
    };
    if owner.session.trim().is_empty() {
        result.availability = Availability::MissingIdentity;
        return WorkResult::PromptHistory(result);
    }
    let cursor = before
        .as_ref()
        .map(|cursor| crate::prompt_history::PromptCursor {
            observed_at_unix_ns: cursor.timestamp,
            event_id: cursor.event_id.clone(),
        });
    let page = read(&owner, cursor.as_ref());
    match page {
        Ok(page) => {
            if let Some(before) = &before
                && (page.requests.is_empty()
                    || page.requests.iter().any(|entry| {
                        entry.snapshot_id != Some(before.snapshot_id)
                            || entry.history_identity.as_deref() != Some(&before.history_identity)
                    }))
            {
                result.availability = Availability::Stale(
                    "The retained prompt window changed; reopen Prompts".into(),
                );
                return WorkResult::PromptHistory(result);
            }
            result.retained = page.retained;
            result.limited = page.limited;
            result.retained_cap = page.retained_cap;
            result.older = page.older.and_then(|cursor| {
                let proof = page.requests.last()?;
                Some(agenturm_ui::PromptHistoryCursor {
                    timestamp: cursor.observed_at_unix_ns,
                    event_id: cursor.event_id,
                    snapshot_id: proof.snapshot_id?,
                    history_identity: proof.history_identity.clone()?,
                })
            });
            result.entries = page
                .requests
                .into_iter()
                .map(|prompt| {
                    let mut anchor = owner.clone();
                    anchor.turn = Some(prompt.turn_id);
                    PromptEntry {
                        anchor,
                        event_id: prompt.event_id,
                        revision: prompt.revision,
                        timestamp: prompt.observed_at_unix_ns,
                        snapshot_id: prompt.snapshot_id,
                        history_identity: prompt.history_identity,
                    }
                })
                .collect();
        }
        Err(crate::prompt_history::PromptHistoryError::MissingIdentity) => {
            result.availability = Availability::MissingIdentity
        }
        Err(crate::prompt_history::PromptHistoryError::Denied(reason)) => {
            result.availability = Availability::Denied(reason)
        }
        Err(crate::prompt_history::PromptHistoryError::Unavailable(reason)) => {
            result.availability = Availability::Unavailable(reason)
        }
    }
    WorkResult::PromptHistory(result)
}

pub(super) fn execute_prompt(
    db: &Path,
    writer: Option<&Store>,
    command: WorkCommand,
) -> Result<WorkResult, String> {
    execute_prompt_with_config(db, writer, command, None)
}

pub(super) fn execute_prompt_with_config(
    db: &Path,
    writer: Option<&Store>,
    command: WorkCommand,
    active: Option<&dyn super::content_preview::ContentSourceConfig>,
) -> Result<WorkResult, String> {
    let file = if active.is_none() {
        prompt_config(db)
    } else {
        Ok(PathBuf::new())
    };
    let config = || match active {
        Some(active) => Ok(active),
        None => file
            .as_ref()
            .map(|path| path as &dyn super::content_preview::ContentSourceConfig)
            .map_err(Clone::clone),
    };
    match command {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        command @ (WorkCommand::Investigate(_) | WorkCommand::RevealInvestigation { .. }) => {
            crate::investigate_cli::cockpit::local(command, db, writer, config()?)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        WorkCommand::Investigate(_) | WorkCommand::RevealInvestigation { .. } => {
            Err("Retained investigations require Linux or macOS".into())
        }
        WorkCommand::Prompts(owner) => prompt_history_page(db, writer, owner, None, config()),
        WorkCommand::PromptPage { anchor, before } => {
            prompt_history_page(db, writer, anchor, before, config())
        }
        WorkCommand::RevealPrompt(prompt, mut delivery) => {
            let config = config()?;
            let source = ExtensionId::parse(&prompt.anchor.source).map_err(string)?;
            super::content_preview::reveal_user_prompt(
                db,
                config,
                &source,
                super::content_preview::PromptSelection {
                    session_id: &prompt.anchor.session,
                    worker_id: prompt.anchor.worker.as_deref(),
                    event_id: &prompt.event_id,
                    revision: prompt.revision,
                    snapshot_id: prompt.snapshot_id,
                    history_identity: prompt.history_identity.as_deref(),
                },
                &mut delivery,
                writer,
            )?;
            Ok(WorkResult::Status(
                "Prompt shown from the verified current source".into(),
            ))
        }
        WorkCommand::Conversation {
            anchor,
            snapshot_id,
            history_identity,
            request_generation,
        } => conversation_page(
            db,
            writer,
            anchor,
            snapshot_id,
            history_identity,
            request_generation,
            config(),
        ),
        WorkCommand::RevealReply(entry, mut delivery) => {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                let config = config()?;
                let source = ExtensionId::parse(&entry.anchor.source)
                    .map_err(|_| "The selected reply source is invalid".to_owned())?;
                let turn = entry
                    .anchor
                    .turn
                    .as_deref()
                    .ok_or_else(|| "The selected reply has no exact turn".to_owned())?;
                let excerpt = super::content_preview::read_assistant_reply_excerpt_cancellable(
                    db,
                    config,
                    &source,
                    super::content_preview::AssistantSelection {
                        session_id: &entry.anchor.session,
                        worker_id: entry.anchor.worker.as_deref(),
                        turn_id: turn,
                        event_id: &entry.event_id,
                        revision: entry.revision,
                        snapshot_id: entry.snapshot_id,
                        history_identity: entry.history_identity.as_deref(),
                    },
                    writer,
                    None,
                )?;
                let mut frame = serde_json::to_vec(&excerpt.text)
                    .map_err(|_| "Cannot encode the verified agent reply".to_owned())?;
                frame.push(b'\n');
                // Delivery waits for the reader's display acknowledgement.
                // Keep that wait off the ordered loader lane so live
                // permission refreshes can invalidate the open reader.
                std::thread::spawn(move || {
                    let _ = delivery.write_all(&frame).and_then(|()| delivery.flush());
                });
                Ok(WorkResult::Status(String::new()))
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                let _ = (entry, delivery);
                Err("Agent replies require Linux or macOS".into())
            }
        }
        WorkCommand::SetAssistantReplyGrant { source_id, grant } => {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                let config = config()?;
                super::content_preview::set_assistant_reply_grant(
                    db, config, &source_id, grant, writer,
                )?;
                Ok(WorkResult::Status(if grant {
                    "Agent reply access approved for this exact source".into()
                } else {
                    "Agent reply access revoked for this exact source".into()
                }))
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            {
                let _ = (db, config, source_id, grant, writer);
                Err("Agent reply approval requires Linux or macOS".into())
            }
        }
        WorkCommand::RevealOperation(operation, mut delivery) => {
            let config = config()?;
            let source = ExtensionId::parse(&operation.source_id).map_err(string)?;
            super::content_preview::reveal_operation_detail(
                db,
                config,
                &source,
                operation.kind,
                &agenturm_store::CodexOperationSelection {
                    session_id: &operation.session_id,
                    worker_id: operation.worker_id.as_deref(),
                    turn_id: Some(&operation.turn_id),
                    operation_id: &operation.operation_id,
                    event_id: &operation.event_id,
                    revision: operation.revision,
                },
                &mut delivery,
                writer,
            )?;
            Ok(WorkResult::Status(String::new()))
        }
        WorkCommand::RevealReviewEdit(edit, mut delivery) => {
            super::content_preview::reveal_review_edit(
                db,
                config()?,
                &edit,
                &mut delivery,
                writer,
            )?;
            Ok(WorkResult::Status(String::new()))
        }
        WorkCommand::RevealChangeDiff {
            selection,
            selected_path,
            original_source_label,
        } => {
            let view = match crate::session_evidence::changes::diff::load_authorized_review_diff(
                db,
                config()?,
                &selection,
                writer,
            ) {
                Ok(payload) => agenturm_ui::changes::diff::DiffView::from_authorized_text(
                    payload.source_label,
                    selected_path.as_deref(),
                    &payload.text,
                ),
                Err(fallback) => crate::session_evidence::changes::diff::fallback_diff_view(
                    original_source_label,
                    selected_path.as_deref(),
                    fallback,
                ),
            };
            Ok(WorkResult::ChangeDiff {
                title: format!(
                    "Change diff · {}",
                    selected_path.as_deref().unwrap_or("recorded edit")
                ),
                lines: view.render_lines(),
            })
        }
        WorkCommand::RevealTelemetry(span, mut delivery) => {
            let selection = super::telemetry_payload_cli::modal_selection(*span)?;
            let opened;
            let store = if let Some(writer) = writer {
                writer
            } else {
                opened = Store::open_collector(db).map_err(string)?;
                &opened
            };
            store
                .with_telemetry_payload(&selection, |payload| {
                    super::telemetry_payload_cli::deliver_modal(payload, &mut delivery)
                })
                .map_err(finding_source_error)?
                .ok_or("Exact retained telemetry payload is unavailable")??;
            Ok(WorkResult::Status(String::new()))
        }
        WorkCommand::RevealTelemetryLog(log, mut delivery) => {
            let selection = super::findings::log_selection(*log);
            let opened;
            let store = if let Some(writer) = writer {
                writer
            } else {
                opened = Store::open_collector(db).map_err(string)?;
                &opened
            };
            store
                .with_telemetry_log_text(&selection, |body| {
                    super::findings::deliver_log_text(body, &mut delivery)
                })
                .map_err(finding_source_error)?
                .ok_or("Captured log text is unavailable")??;
            Ok(WorkResult::Status(String::new()))
        }
        WorkCommand::RevealEvalDetail(detail, mut delivery) => {
            let selection = super::eval_detail_cli::modal_selection(*detail);
            let opened;
            let store = if let Some(writer) = writer {
                writer
            } else {
                opened = Store::open_collector(db).map_err(string)?;
                &opened
            };
            store
                .with_eval_result_detail(&selection, |body| {
                    super::eval_detail_cli::deliver_modal(body, &mut delivery)
                })
                .map_err(finding_source_error)?
                .ok_or("Exact retained evaluation detail is unavailable")??;
            Ok(WorkResult::Status(String::new()))
        }
        WorkCommand::RevealFailedEvalFinding {
            detail,
            history_identity,
            evidence_snapshot,
            mut delivery,
        } => {
            let selection = agenturm_store::EvalFindingSelection {
                detail: super::eval_detail_cli::modal_selection(*detail),
                history_identity,
                evidence_snapshot,
            };
            let opened;
            let store = if let Some(writer) = writer {
                writer
            } else {
                opened = Store::open_collector(db).map_err(string)?;
                &opened
            };
            store
                .with_failed_eval_finding(&selection, |body| {
                    super::eval_detail_cli::deliver_modal(body, &mut delivery)
                })
                .map_err(finding_source_error)?
                .ok_or("Failed evaluation changed or detail is unavailable")??;
            Ok(WorkResult::Status(String::new()))
        }
        _ => Err("Unsupported prompt request".into()),
    }
}

fn prompt_config(db: &Path) -> Result<PathBuf, String> {
    let config = std::env::var_os("AGENTURM_CONTENT_CONFIG")
        .map_or_else(|| db.with_file_name("sources.json"), PathBuf::from);
    if config.is_file() {
        Ok(config)
    } else {
        Err(
            "Set AGENTURM_CONTENT_CONFIG to the collection config used to verify the prompt source."
                .into(),
        )
    }
}

fn finding_source_error(error: agenturm_store::StoreError) -> String {
    if matches!(error, agenturm_store::StoreError::StaleContentGrant) {
        agenturm_ui::FINDING_PERMISSION_REQUIRED.to_owned()
    } else {
        error.to_string()
    }
}

fn string(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn tasks(ledger: &WorkspaceLedger, before: Option<u64>) -> Result<WorkResult, String> {
    let page = ledger.list_tasks(WORK_PAGE_SIZE, before).map_err(string)?;
    let items = page
        .items
        .into_iter()
        .map(|task| TaskEntry {
            id: task.id,
            revision: task.revision,
            anchor: task.anchor.map(from_store),
            title: task.title,
            note: task.note,
            completed: task.completed,
            workspace_directory: task.workspace_directory,
        })
        .collect::<Vec<_>>();
    let next_actions = items
        .iter()
        .filter_map(|task| {
            let (_, brief) = ledger.task_brief(task.id).ok().flatten()?;
            let next = brief.next_action.trim();
            (!next.is_empty()).then(|| (task.id, brief.next_action.clone()))
        })
        .collect();
    Ok(WorkResult::TaskPage {
        items,
        older: page.next_before,
        next_actions,
    })
}

fn task_brief(ledger: &WorkspaceLedger, id: u64) -> Result<WorkResult, String> {
    let (task, brief) = ledger
        .task_brief(id)
        .map_err(string)?
        .ok_or("That task is no longer available")?;
    Ok(WorkResult::TaskBrief {
        id: task.id,
        revision: Some(task.revision),
        intent: brief.intent,
        acceptance_criteria: brief.acceptance_criteria,
        constraints: brief.constraints,
        open_questions: brief.open_questions,
        next_action: brief.next_action,
    })
}

fn task_decisions(ledger: &WorkspaceLedger, id: u64) -> Result<WorkResult, String> {
    let (task, decisions) = ledger
        .task_decisions(id)
        .map_err(string)?
        .ok_or("That task is no longer available")?;
    Ok(WorkResult::TaskDecisions {
        id: task.id,
        revision: Some(task.revision),
        items: decisions
            .into_iter()
            .map(|item| TaskDecisionEntry {
                id: item.id,
                kind: item.decision.kind.as_str().to_owned(),
                text: item.decision.text,
                rationale: item.decision.rationale,
                scope: item.decision.scope,
                supersedes: item.decision.supersedes_id,
            })
            .collect(),
    })
}

fn task_links(ledger: &WorkspaceLedger, id: u64) -> Result<WorkResult, String> {
    let links = ledger.task_links(id, 100).map_err(string)?;
    Ok(WorkResult::TaskLinks {
        id,
        items: links.into_iter().map(from_store).collect(),
    })
}

fn task_workspace(ledger: &WorkspaceLedger, id: u64) -> Result<WorkResult, String> {
    let Some(workspace) = ledger.task_workspace_snapshot(id).map_err(string)? else {
        return Ok(WorkResult::Status(
            "No Git workspace captured. Press G to enter a repository directory.".into(),
        ));
    };
    let branch = workspace
        .branch
        .as_deref()
        .unwrap_or("Detached or unavailable");
    Ok(WorkResult::TaskWorkspace {
        root: workspace.repository_root,
        head: workspace
            .head_commit
            .unwrap_or_else(|| "No commit recorded".into()),
        summary: format!(
            "Branch  {branch}\nStaged  {}\nUnstaged  {}\nUntracked  {}",
            workspace.staged_changes, workspace.unstaged_changes, workspace.untracked_files,
        ),
    })
}

fn handoffs(ledger: &WorkspaceLedger, before: Option<u64>) -> Result<WorkResult, String> {
    let page = ledger
        .list_handoffs(WORK_PAGE_SIZE, before)
        .map_err(string)?;
    let projects = handoff_project_fallbacks(ledger);
    Ok(WorkResult::Handoffs {
        items: page
            .items
            .into_iter()
            .map(|handoff| {
                let from = from_store(handoff.from);
                let to = from_store(handoff.to);
                let from_project = projects
                    .get(&(
                        from.source.clone(),
                        from.session.clone(),
                        from.worker.clone(),
                    ))
                    .cloned();
                let to_project = projects
                    .get(&(to.source.clone(), to.session.clone(), to.worker.clone()))
                    .cloned();
                HandoffEntry {
                    id: handoff.id,
                    from,
                    to,
                    from_project,
                    to_project,
                    note: handoff.note,
                }
            })
            .collect(),
        older: page.next_before,
    })
}

fn handoff_project_fallbacks(
    ledger: &WorkspaceLedger,
) -> std::collections::BTreeMap<(String, String, Option<String>), String> {
    let Ok(page) =
        ledger.list_tasks_including_archived(agenturm_store::MAX_WORKSPACE_PAGE_SIZE, None, true)
    else {
        return Default::default();
    };
    if page.next_before.is_some() {
        return Default::default();
    }
    let mut projects = std::collections::BTreeMap::new();
    let mut conflicts = std::collections::BTreeSet::new();
    for task in page.items {
        let (Some(anchor), Some(directory)) = (task.anchor, task.workspace_directory) else {
            continue;
        };
        let path = directory.trim().trim_end_matches(['/', '\\']);
        let Some(project) = Path::new(path)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
        else {
            continue;
        };
        let key = (
            anchor.harness_id.as_str().to_owned(),
            anchor.session_id,
            anchor.worker_id,
        );
        match projects.get(&key) {
            Some(existing) if existing != &project => {
                conflicts.insert(key);
            }
            Some(_) => {}
            None => {
                projects.insert(key, project);
            }
        }
    }
    for key in conflicts {
        projects.remove(&key);
    }
    projects
}

fn to_store(anchor: WorkAnchor) -> Result<WorkspaceAnchor, String> {
    Ok(WorkspaceAnchor {
        harness_id: ExtensionId::parse(anchor.source).map_err(string)?,
        session_id: anchor.session,
        worker_id: anchor.worker,
        turn_id: anchor.turn,
    })
}

fn from_store(anchor: WorkspaceAnchor) -> WorkAnchor {
    WorkAnchor {
        source: anchor.harness_id.as_str().into(),
        session: anchor.session_id,
        worker: anchor.worker_id,
        turn: anchor.turn_id,
    }
}

pub(super) fn request_key(row: &RequestEntry) -> Result<(WorkspaceAnchor, String, u32), String> {
    Ok((
        to_store(row.owner.clone())?,
        row.event_id.clone(),
        row.revision,
    ))
}

pub(super) struct PendingRequestPage {
    pub items: Vec<RequestEntry>,
    pub partial: bool,
    pub next: Option<agenturm_ui::RequestContinuation>,
}

fn indexed_pending(
    store: &impl super::HistoryReader,
    query: &agenturm_store::request_index_page::RequestQuery,
) -> Result<Option<PendingRequestPage>, String> {
    let history_identity = store.workspace_history_identity();
    let Some(page) = store.query_pending_requests(query)? else {
        return Ok(None);
    };
    if query.snapshot_id.is_some_and(|id| id != page.snapshot_id)
        || history_identity != store.workspace_history_identity()
    {
        return Err("The selected request history changed".into());
    }
    let proof = RequestProof {
        snapshot_id: page.snapshot_id,
        history_identity,
    };
    let next = page
        .next
        .map(|cursor| {
            Ok::<_, String>(agenturm_ui::RequestContinuation {
                proof: proof.clone(),
                token: serde_json::to_string(&cursor).map_err(string)?,
            })
        })
        .transpose()?;
    let items = page
        .pending
        .into_iter()
        .map(|row| RequestEntry {
            owner: from_store(row.owner),
            event_id: row.event_id,
            revision: row.revision,
            timestamp: row.timestamp,
            reason: row.reason,
            kind: Some(row.kind),
            command: None,
            seen: false,
            proof: proof.clone(),
        })
        .collect();
    Ok(Some(PendingRequestPage {
        items,
        partial: page.partial,
        next,
    }))
}

fn pending_query(
    owner: Option<&WorkAnchor>,
    snapshot_id: Option<ReadSnapshot>,
) -> Result<agenturm_store::request_index_page::RequestQuery, String> {
    Ok(agenturm_store::request_index_page::RequestQuery {
        source_id: owner
            .map(|owner| ExtensionId::parse(&owner.source))
            .transpose()
            .map_err(string)?,
        session_id: owner.map(|owner| owner.session.clone()),
        snapshot_id,
        after: None,
        limit: MAX_REQUESTS,
    })
}

fn pending_requests(
    store: &impl super::HistoryReader,
    owner: Option<&WorkAnchor>,
    snapshot_id: Option<ReadSnapshot>,
) -> Result<(Vec<RequestEntry>, bool), String> {
    let mut query = pending_query(owner, snapshot_id)?;
    let Some(mut page) = indexed_pending(store, &query)? else {
        return fallback_pending(store, owner, snapshot_id);
    };
    // Non-paged consumers share the predicate but can collect several pinned
    // pages. A real scan cap is incomplete coverage; a Home continuation isn't.
    let mut items = page.items;
    let mut partial = page.partial;
    for _ in 0..7 {
        let Some(next) = page.next else {
            break;
        };
        query.snapshot_id = Some(next.proof.snapshot_id);
        query.after = Some(serde_json::from_str(&next.token).map_err(string)?);
        page = indexed_pending(store, &query)?.ok_or("Pending request index became unavailable")?;
        items.append(&mut page.items);
        partial |= page.partial;
    }
    if page.next.is_some() {
        if owner.is_some() {
            return Err("Too many pending requests to verify this session".into());
        }
        partial = true;
    }
    items.sort_by(|a, b| {
        (b.timestamp, &b.owner.source, &b.event_id).cmp(&(
            a.timestamp,
            &a.owner.source,
            &a.event_id,
        ))
    });
    Ok((items, partial))
}

fn fallback_pending(
    store: &impl super::HistoryReader,
    owner: Option<&WorkAnchor>,
    snapshot_id: Option<ReadSnapshot>,
) -> Result<(Vec<RequestEntry>, bool), String> {
    let query = ObservationQuery {
        harness_id: owner.map(|owner| owner.source.clone()),
        session_id: owner.map(|owner| owner.session.clone()),
        snapshot_id,
        ..ObservationQuery::latest(WORKFLOW_EVIDENCE_LIMIT)
    };
    let page = if owner.is_some() {
        store
            .query_projected_history(
                &query,
                &agenturm_kernel::retained_history::HistoryProjection::RequestTransitions,
                None,
                None,
            )
            .or_else(|_| store.query_observations(&query).map_err(string))?
    } else {
        // Keep the compatibility window and its coverage semantics for readers
        // or retained snapshots not covered by a ready request index.
        store.query_observations(&query).map_err(string)?
    };
    if snapshot_id.is_some_and(|snapshot| snapshot != page.snapshot_id) {
        return Err("The selected request history snapshot changed".into());
    }
    let proof = RequestProof {
        snapshot_id: page.snapshot_id,
        history_identity: store.workspace_history_identity(),
    };
    let mut results = project_requests(&page.observations, &proof);
    let native =
        store.query_native_attention(&agenturm_store::native_attention::NativeAttentionQuery {
            source_id: owner
                .map(|value| ExtensionId::parse(&value.source))
                .transpose()
                .map_err(string)?,
            session_id: owner.map(|value| value.session.clone()),
            snapshot_id: Some(page.snapshot_id),
            limit: MAX_REQUESTS,
            include_receiver_clock: false,
        })?;
    if native.snapshot_id != page.snapshot_id {
        return Err("Native attention history changed; refresh Workflow".into());
    }
    for request in native.pending {
        let (kind, reason) = match request.kind {
            agenturm_kernel::native_attention::NativeAttentionKind::ApprovalRequested => {
                (NativeRequestKind::Approval, "native_approval_request")
            }
            agenturm_kernel::native_attention::NativeAttentionKind::ReplyRequested => {
                (NativeRequestKind::UserInput, "native_user_input_request")
            }
            _ => continue,
        };
        results.push(RequestEntry {
            owner: WorkAnchor {
                source: request.scope.source_id,
                session: request.scope.session_id,
                turn: Some(request.scope.turn_id),
                worker: request.scope.worker_id,
            },
            event_id: request.event_id,
            revision: 0,
            timestamp: request.receipt_time_unix_ns,
            command: None,
            reason: reason.into(),
            kind: Some(kind),
            seen: false,
            proof: proof.clone(),
        });
    }
    results.sort_by(|a, b| {
        (b.timestamp, &b.owner.source, &b.event_id).cmp(&(
            a.timestamp,
            &a.owner.source,
            &a.event_id,
        ))
    });
    results.dedup_by(|left, right| same_request(left, right) && left.timestamp == right.timestamp);
    let partial = page.has_more || native.truncated || results.len() > MAX_REQUESTS;
    results.truncate(MAX_REQUESTS);
    Ok((results, partial))
}

pub(super) fn pending_requests_with_seen(
    store: &impl super::HistoryReader,
    ledger: &WorkspaceLedger,
) -> Result<(Vec<RequestEntry>, bool), String> {
    requests_with_seen(store, ledger, None, None)
}

pub(super) fn roster_pending(
    store: &impl super::HistoryReader,
    db: &Path,
    snapshot_id: ReadSnapshot,
) -> Result<(Vec<RequestEntry>, bool), String> {
    requests_with_seen(store, &store.workspace_ledger(db)?, None, Some(snapshot_id))
}

pub(super) fn roster_pending_page(
    store: &impl super::HistoryReader,
    db: &Path,
    snapshot_id: ReadSnapshot,
    from: Option<&agenturm_ui::RequestContinuation>,
) -> Result<PendingRequestPage, String> {
    let ledger = store.workspace_ledger(db)?;
    let mut query = pending_query(None, Some(snapshot_id))?;
    if let Some(from) = from {
        if from.proof.history_identity.is_none()
            || from.proof.history_identity != store.workspace_history_identity()
            || from.proof.snapshot_id != snapshot_id
            || from.token.len() > 32 * 1024
        {
            return Err(
                "The pending request continuation no longer belongs to this history".into(),
            );
        }
        query.after = Some(serde_json::from_str(&from.token).map_err(string)?);
    }
    if let Some(mut page) = indexed_pending(store, &query)? {
        apply_seen(&ledger, &mut page.items)?;
        return Ok(page);
    }
    if from.is_some() {
        return Err("Pending request index became unavailable; refresh Home".into());
    }
    let (mut items, partial) = fallback_pending(store, None, Some(snapshot_id))?;
    apply_seen(&ledger, &mut items)?;
    Ok(PendingRequestPage {
        items,
        partial,
        next: None,
    })
}

pub(super) fn indexed_pending_with_seen_at(
    store: &impl super::HistoryReader,
    ledger: &WorkspaceLedger,
    snapshot_id: ReadSnapshot,
) -> Result<Option<PendingRequestPage>, String> {
    let mut page = indexed_pending(store, &pending_query(None, Some(snapshot_id))?)?;
    if let Some(page) = &mut page {
        apply_seen(ledger, &mut page.items)?;
    }
    Ok(page)
}

fn requests_with_seen(
    store: &impl super::HistoryReader,
    ledger: &WorkspaceLedger,
    owner: Option<&WorkAnchor>,
    snapshot_id: Option<ReadSnapshot>,
) -> Result<(Vec<RequestEntry>, bool), String> {
    let (mut items, partial) = pending_requests(store, owner, snapshot_id)?;
    apply_seen(ledger, &mut items)?;
    Ok((items, partial))
}

pub(super) fn apply_seen(
    ledger: &WorkspaceLedger,
    items: &mut [RequestEntry],
) -> Result<(), String> {
    for chunk in items.chunks_mut(agenturm_store::MAX_WORKSPACE_PAGE_SIZE) {
        let keys = chunk
            .iter()
            .map(request_key)
            .collect::<Result<Vec<_>, _>>()?;
        let seen = ledger.seen_requests(&keys).map_err(string)?;
        for (item, key) in chunk.iter_mut().zip(keys) {
            item.seen = seen.contains(&key);
        }
    }
    Ok(())
}

fn session_attention(
    store: &impl super::HistoryReader,
    db: &Path,
    session: RecordedSession,
) -> Result<WorkResult, String> {
    if session.history_identity.is_none()
        || session.history_identity != store.workspace_history_identity()
    {
        return Err(
            "The selected session no longer belongs to this history. Refresh Agents.".into(),
        );
    }
    let ledger = store.workspace_ledger(db)?;
    let (mut items, partial) = requests_with_seen(
        store,
        &ledger,
        Some(&WorkAnchor::from(&session)),
        Some(session.snapshot_id),
    )?;
    if partial {
        return Err("The selected session's pending requests could not be read completely".into());
    }
    items.retain(|item| !item.seen);
    let (mut current, partial) =
        requests_with_seen(store, &ledger, Some(&WorkAnchor::from(&session)), None)?;
    if partial {
        return Err("The current session's pending requests could not be read completely".into());
    }
    current.retain(|item| !item.seen);
    match current.as_slice() {
        [] => Ok(WorkResult::Status(
            "No unseen pending request for this session".into(),
        )),
        [item] if items.len() == 1 && same_request(&items[0], item) => {
            mark_seen(store, db, item.clone())
        }
        [item] if !items.iter().any(|prior| same_request(prior, item)) => {
            Err("The selected session's request changed. Refresh Agents.".into())
        }
        _ => Ok(WorkResult::AttentionRequests(current)),
    }
}

fn same_request(left: &RequestEntry, right: &RequestEntry) -> bool {
    left.owner == right.owner
        && left.event_id == right.event_id
        && left.revision == right.revision
        && left.proof.history_identity == right.proof.history_identity
        && left.proof.snapshot_id.incarnation() == right.proof.snapshot_id.incarnation()
}

fn verified_route<'a>(
    store: &impl super::HistoryReader,
    db: &Path,
    request: &'a RequestEntry,
    sources: Option<&super::discovery::SourceAuthority>,
) -> Result<super::workflow_route::NativeRoute<'a>, String> {
    let sources = sources.ok_or("No configured native source was verified for this request")?;
    verify_current_request(store, request)?;
    let route = super::workflow_route::NativeRoute::bind(&request.owner, Some(sources))?;
    // A long-lived local reader can still have a replaced history open.
    if store.session_title_store().is_some() {
        let current = Store::open_read_only(db).map_err(string)?;
        if Some(current.history_identity().map_err(string)?) != request.proof.history_identity
            || current.read_incarnation().map_err(string)?
                != request.proof.snapshot_id.incarnation()
        {
            return Err("The selected request history changed".into());
        }
    }
    Ok(route)
}

pub(crate) fn verify_current_request(
    store: &impl super::HistoryReader,
    item: &RequestEntry,
) -> Result<(), String> {
    if item.proof.history_identity.is_none()
        || item.proof.history_identity != store.workspace_history_identity()
    {
        return Err("The selected request no longer belongs to this history".into());
    }
    let matches = |candidate: &RequestEntry| same_request(item, candidate);
    let (original, original_partial) =
        pending_requests(store, Some(&item.owner), Some(item.proof.snapshot_id))?;
    let (current, current_partial) = pending_requests(store, Some(&item.owner), None)?;
    if original_partial
        || current_partial
        || !original.iter().any(matches)
        || !current.iter().any(matches)
    {
        return Err("This exact request changed, is no longer pending, or its history is incomplete. Refresh Agents or Workflow.".into());
    }
    Ok(())
}

fn mark_seen(
    store: &impl super::HistoryReader,
    db: &Path,
    item: RequestEntry,
) -> Result<WorkResult, String> {
    let ledger = store.workspace_ledger(db)?;
    verify_current_request(store, &item)?;
    // The local reader may still have the previous inode open after an
    // external replacement. Match the ledger's current history before writing.
    if store.session_title_store().is_some() {
        let current = Store::open_read_only(db).map_err(string)?;
        if Some(current.history_identity().map_err(string)?) != item.proof.history_identity
            || current.read_incarnation().map_err(string)? != item.proof.snapshot_id.incarnation()
        {
            return Err("The selected request history changed".into());
        }
    }
    let (owner, event, revision) = request_key(&item)?;
    ledger
        .mark_request_seen(&owner, &event, revision)
        .map_err(string)?;
    Ok(WorkResult::Seen(item))
}

pub(super) fn project_requests(rows: &[Observation], proof: &RequestProof) -> Vec<RequestEntry> {
    request_projection::pending_requests(rows)
        .into_iter()
        .map(|row| RequestEntry {
            owner: from_store(row.owner),
            event_id: row.event_id,
            revision: row.revision,
            timestamp: row.timestamp,
            reason: row.reason.to_owned(),
            kind: Some(row.kind),
            command: None,
            seen: false,
            proof: proof.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::HistoryReader;
    use agenturm_kernel::{ObservationIdentity, ObservationKind};

    fn execute(
        store: &impl crate::HistoryReader,
        db: &Path,
        command: WorkCommand,
    ) -> Result<WorkResult, String> {
        super::execute(
            store,
            db,
            command,
            None,
            &std::sync::atomic::AtomicBool::new(false),
        )
    }

    fn scratch(name: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "agenturm-parity-{name}-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&directory).unwrap();
        directory
    }

    #[test]
    fn request_live_status_uses_exact_scope_and_never_treats_a_tool_result_as_resolution() {
        use agenturm_kernel::ObservationStore;
        use agenturm_ui::RequestLiveStatus;
        let dir = scratch("live-request");
        let db = dir.join("history.sqlite");
        let mut store = Store::open(&db).unwrap();
        let source = ExtensionId::parse("harness.codex").unwrap();
        let event = |id: &str, timestamp, turn: &str, worker: Option<&str>, kind| {
            let mut identity = ObservationIdentity::session("owner");
            identity.turn_id = Some(turn.into());
            identity.worker_id = worker.map(str::to_owned);
            Observation {
                harness_id: source.clone(),
                identity,
                event_id: id.into(),
                revision: 0,
                observed_at_unix_ns: timestamp,
                kind,
            }
        };
        let lifecycle = |state: &str, reason: Option<&str>| ObservationKind::Lifecycle {
            state: state.into(),
            reason_code: reason.map(str::to_owned),
        };
        let wait = event(
            "request",
            10,
            "selected",
            None,
            lifecycle("paused", Some("codex_approval_request")),
        );
        store.commit(source.as_str(), None, "a", &[wait]).unwrap();
        let pinned = pending_requests(&store, None, None).unwrap().0.remove(0);
        let state = |store: &Store| {
            let WorkResult::RequestStatus {
                request,
                status,
                watermark,
            } = request_status::read(
                store,
                &db,
                Box::new(pinned.clone()),
                &std::sync::atomic::AtomicBool::new(false),
            )
            else {
                unreachable!()
            };
            assert_eq!(*request, pinned);
            if let Some(snapshot) = watermark {
                assert_eq!(
                    snapshot.incarnation(),
                    pinned.proof.snapshot_id.incarnation()
                );
                assert!(snapshot.watermark() >= pinned.proof.snapshot_id.watermark());
            }
            status
        };
        store
            .commit(
                source.as_str(),
                Some("a"),
                "b",
                &[
                    event(
                        "tool",
                        11,
                        "selected",
                        None,
                        ObservationKind::Tool {
                            category: "shell".into(),
                            result: "succeeded".into(),
                            operation: None,
                        },
                    ),
                    event(
                        "worker-resume",
                        12,
                        "selected",
                        Some("worker"),
                        lifecycle("running", None),
                    ),
                    event(
                        "other-turn",
                        13,
                        "elsewhere",
                        None,
                        lifecycle("completed", None),
                    ),
                ],
            )
            .unwrap();
        assert_eq!(state(&store), RequestLiveStatus::Pending);
        store
            .commit(
                source.as_str(),
                Some("b"),
                "c",
                &[event(
                    "resume",
                    14,
                    "selected",
                    None,
                    lifecycle("running", None),
                )],
            )
            .unwrap();
        assert_eq!(state(&store), RequestLiveStatus::Working);
        store
            .commit(
                source.as_str(),
                Some("c"),
                "d",
                &[event(
                    "complete",
                    15,
                    "selected",
                    None,
                    lifecycle("completed", None),
                )],
            )
            .unwrap();
        assert_eq!(state(&store), RequestLiveStatus::ForReview);
        store.prune_observations_before(11).unwrap();
        assert_eq!(state(&store), RequestLiveStatus::Incomplete);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn active_prompt_authority_does_not_load_a_separate_config_file() {
        struct Active(std::cell::Cell<usize>);
        impl super::super::content_preview::ContentSourceConfig for Active {
            fn resolve_content_source(
                &self,
                _: &ExtensionId,
            ) -> Result<agenturm_content::ResolvedSource, String> {
                self.0.set(self.0.get() + 1);
                Err("Active source is unavailable".into())
            }
        }
        let active = Active(std::cell::Cell::new(0));
        let root =
            std::env::temp_dir().join(format!("agenturm-active-authority-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let db = root.join("history.sqlite");
        let store = Store::open_collector(&db).unwrap();
        let result = execute_prompt_with_config(
            &db,
            Some(&store),
            WorkCommand::Prompts(WorkAnchor {
                source: "harness.codex.active".into(),
                session: "active".into(),
                worker: None,
                turn: None,
            }),
            Some(&active),
        )
        .unwrap();
        let WorkResult::PromptHistory(page) = result else {
            panic!("prompt page")
        };
        assert_eq!(active.0.get(), 1);
        assert_eq!(
            page.availability,
            agenturm_ui::PromptAvailability::Denied("Active source is unavailable".into())
        );
        assert!(!root.join("sources.json").exists());
        drop(store);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn saved_handoffs_resolve_task_workspace_project_fallbacks() {
        use agenturm_kernel::ObservationStore;
        let directory = scratch("handoff-projects");
        let db = directory.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let observation = |session: &str| Observation {
            harness_id: ExtensionId::parse("harness.fixture").unwrap(),
            event_id: session.into(),
            revision: 0,
            identity: ObservationIdentity::session(session),
            observed_at_unix_ns: 1,
            kind: ObservationKind::Message {
                role: "user".into(),
            },
        };
        store
            .commit(
                "harness.fixture",
                None,
                "seed",
                &[observation("from-session"), observation("to-session")],
            )
            .unwrap();
        let ledger = store.workspace_ledger(&db).unwrap();
        let from = WorkspaceAnchor {
            harness_id: ExtensionId::parse("harness.fixture").unwrap(),
            session_id: "from-session".into(),
            worker_id: None,
            turn_id: None,
        };
        let to = WorkspaceAnchor {
            session_id: "to-session".into(),
            ..from.clone()
        };
        let from_dir = directory.join("payments-web");
        let to_dir = directory.join("payments-api");
        std::fs::create_dir_all(&from_dir).unwrap();
        std::fs::create_dir_all(&to_dir).unwrap();
        ledger
            .create_task_in_workspace(
                Some(&from),
                "Checkout review",
                "",
                Some(from_dir.to_str().unwrap()),
            )
            .unwrap();
        ledger
            .create_task_in_workspace(
                Some(&to),
                "Checkout review",
                "",
                Some(to_dir.to_str().unwrap()),
            )
            .unwrap();
        ledger.create_handoff(&from, &to, "note").unwrap();
        let WorkResult::Handoffs { items, .. } = handoffs(&ledger, None).unwrap() else {
            panic!("handoffs");
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].from_project.as_deref(), Some("payments-web"));
        assert_eq!(items[0].to_project.as_deref(), Some("payments-api"));
        drop(ledger);
        drop(store);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn saved_handoff_preview_and_export_never_resolve_a_colliding_task_id() {
        use agenturm_kernel::ObservationStore;
        let directory = scratch("handoff-identity");
        let db = directory.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let observation = |session: &str| Observation {
            harness_id: ExtensionId::parse("harness.fixture").unwrap(),
            event_id: session.into(),
            revision: 0,
            identity: ObservationIdentity::session(session),
            observed_at_unix_ns: 1,
            kind: ObservationKind::Message {
                role: "user".into(),
            },
        };
        store
            .commit(
                "harness.fixture",
                None,
                "seed",
                &[observation("from-session"), observation("to-session")],
            )
            .unwrap();
        let ledger = store.workspace_ledger(&db).unwrap();
        let task = ledger
            .create_task(None, "UNRELATED_TASK_MARKER", "UNRELATED_TASK_NOTE")
            .unwrap();
        let from = WorkspaceAnchor {
            harness_id: ExtensionId::parse("harness.fixture").unwrap(),
            session_id: "from-session".into(),
            worker_id: None,
            turn_id: None,
        };
        let to = WorkspaceAnchor {
            session_id: "to-session".into(),
            ..from.clone()
        };
        let handoff = ledger
            .create_handoff(&from, &to, "SELECTED_HANDOFF_MARKER")
            .unwrap();
        assert_eq!(
            task.id, handoff.id,
            "independent numeric namespaces must actually collide in this regression"
        );
        let WorkResult::HandoffPreview { text, .. } = execute(
            &store,
            &db,
            WorkCommand::PreviewHandoff {
                id: handoff.id,
                format: "markdown".into(),
            },
        )
        .unwrap() else {
            panic!("preview");
        };
        assert!(
            text.contains("SELECTED_HANDOFF_MARKER")
                && text.contains("from-session")
                && text.contains("to-session")
        );
        assert!(!text.contains("UNRELATED_TASK"));
        let destination = directory.join("export");
        execute(
            &store,
            &db,
            WorkCommand::ExportHandoffAs {
                id: handoff.id,
                directory: destination.display().to_string(),
            },
        )
        .unwrap();
        for name in ["handoff.md", "handoff.html"] {
            let text = std::fs::read_to_string(destination.join(name)).unwrap();
            assert!(text.contains("SELECTED_HANDOFF_MARKER"));
            assert!(!text.contains("UNRELATED_TASK"));
        }
        assert!(
            execute(
                &store,
                &db,
                WorkCommand::ExportHandoffAs {
                    id: handoff.id,
                    directory: destination.display().to_string()
                }
            )
            .is_err()
        );
        ledger.delete_handoff(handoff.id).unwrap();
        assert!(
            execute(
                &store,
                &db,
                WorkCommand::PreviewHandoff {
                    id: handoff.id,
                    format: "markdown".into()
                }
            )
            .is_err()
        );
        assert!(ledger.task(task.id).unwrap().is_some());
        drop(ledger);
        drop(store);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn review_receipt_preserves_older_page_snapshot_and_rejects_changed_proofs() {
        use agenturm_kernel::ObservationStore;
        let directory = scratch("review-proof");
        let db = directory.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let observation = |id: usize| Observation {
            harness_id: ExtensionId::parse("harness.fixture").unwrap(),
            event_id: format!("event-{id:04}"),
            revision: 0,
            identity: ObservationIdentity::session("review-session"),
            observed_at_unix_ns: id as u64,
            kind: ObservationKind::Message {
                role: "user".into(),
            },
        };
        let rows = (1..=503).map(observation).collect::<Vec<_>>();
        store
            .commit("harness.fixture", None, "seed", &rows)
            .unwrap();
        let mut query = ObservationQuery {
            harness_id: Some("harness.fixture".into()),
            session_id: Some("review-session".into()),
            ..ObservationQuery::latest(crate::INSPECT_PAGE_SIZE)
        };
        let first = store.query_observations(&query).unwrap();
        query.before = first.older_position();
        query.snapshot_id = Some(first.snapshot_id);
        let older = store.query_observations(&query).unwrap();
        assert_eq!(older.observations.len(), 3);
        let pinned = agenturm_ui::PinnedReviewQuery {
            anchor: WorkAnchor {
                source: "harness.fixture".into(),
                session: "review-session".into(),
                worker: None,
                turn: None,
            },
            snapshot_id: older.snapshot_id,
            history_identity: store.workspace_history_identity().unwrap(),
            version: None,
            before: query.before,
            include_reviews: false,
            all_workers: true,
            events: older
                .observations
                .iter()
                .map(|row| agenturm_kernel::ObservationPosition {
                    observed_at_unix_ns: row.observed_at_unix_ns,
                    harness_id: row.harness_id.as_str().into(),
                    event_id: row.event_id.clone(),
                    revision: row.revision,
                    snapshot_id: older.snapshot_id,
                })
                .collect(),
        };
        store
            .commit("harness.fixture", Some("seed"), "new", &[observation(504)])
            .unwrap();
        let text = crate::review_receipt_for_scope(&store, &db, &pinned, "json", None).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["observations"].as_array().unwrap().len(), 3);
        assert!(
            text.contains("event-0001")
                && !text.contains("event-0504")
                && !text.contains("event-0503")
        );
        let mut stale = pinned.clone();
        stale.history_identity = "replaced-history".into();
        assert!(crate::review_receipt_for_scope(&store, &db, &stale, "json", None).is_err());
        let mut wrong_page = pinned.clone();
        wrong_page.before = None;
        assert!(crate::review_receipt_for_scope(&store, &db, &wrong_page, "json", None).is_err());
        let mut forged = pinned.clone();
        forged.events[0].revision += 1;
        assert!(crate::review_receipt_for_scope(&store, &db, &forged, "json", None).is_err());
        drop(store);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn review_receipt_resolves_corrected_and_moved_events_for_loaded_reviews() {
        use crate::{AgenturmApp, HistorySelection, load_workspace_history};
        use agenturm_kernel::{
            ObservationIdentity, ObservationKind, ObservationPosition, ObservationStore,
        };
        use agenturm_ui::{PinnedReviewQuery, SessionView};

        let directory = scratch("review-corrected-receipt");
        let db = directory.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let source = "harness.fixture";
        let session_id = "review-session";
        let turn_id = "turn-1";
        let check = |id: &str, revision, at, result: &str, session: &str, turn: &str| {
            let mut identity = ObservationIdentity::session(session);
            identity.turn_id = Some(turn.into());
            Observation {
                harness_id: ExtensionId::parse(source).unwrap(),
                event_id: id.into(),
                revision,
                identity,
                observed_at_unix_ns: at,
                kind: ObservationKind::Check {
                    category: "test".into(),
                    result: result.into(),
                },
            }
        };
        store
            .commit(
                source,
                None,
                "cursor-1",
                &[
                    check("check-corrected", 0, 10, "failed", session_id, turn_id),
                    check("check-moved-turn", 0, 11, "failed", session_id, turn_id),
                    check("check-moved-session", 0, 12, "failed", session_id, turn_id),
                ],
            )
            .unwrap();
        store
            .commit(
                source,
                Some("cursor-1"),
                "cursor-2",
                &[
                    check("check-corrected", 1, 20, "passed", session_id, turn_id),
                    check("check-moved-turn", 1, 21, "passed", session_id, "turn-2"),
                    check(
                        "check-moved-session",
                        1,
                        22,
                        "passed",
                        "other-session",
                        turn_id,
                    ),
                ],
            )
            .unwrap();
        let identity = store.workspace_history_identity().unwrap();
        let sessions = store
            .query_sessions(&agenturm_store::SessionQuery::latest(10))
            .unwrap();
        let summary = sessions
            .sessions
            .iter()
            .find(|session| session.session_id == session_id)
            .expect("review session summary");
        let mut session =
            crate::basic_recorded_session(summary, sessions.snapshot_id, Some(&identity));
        session.worker_id = None;
        let mut app = AgenturmApp::empty_composition();
        let session_page = load_workspace_history(
            &mut app,
            &store,
            &db,
            HistorySelection::Session(session.clone(), SessionView::Review),
            None,
            false,
        )
        .unwrap();
        assert_eq!(session_page.snapshot.observations.len(), 2);
        assert!(
            session_page
                .snapshot
                .observations
                .iter()
                .all(|row| row.revision == 1)
        );
        let pin = |page: &agenturm_ui::HistoryPage, anchor: WorkAnchor, all_workers: bool| {
            PinnedReviewQuery {
                anchor,
                snapshot_id: page.snapshot.history_snapshot_id,
                history_identity: identity.clone(),
                version: None,
                before: None,
                include_reviews: false,
                all_workers,
                events: page
                    .snapshot
                    .observations
                    .iter()
                    .map(|row| ObservationPosition {
                        observed_at_unix_ns: row.observed_at_unix_ns,
                        harness_id: row.harness_id.as_str().into(),
                        event_id: row.event_id.clone(),
                        revision: row.revision,
                        snapshot_id: page.snapshot.history_snapshot_id,
                    })
                    .collect(),
            }
        };
        let session_pinned = pin(
            &session_page,
            WorkAnchor {
                source: source.into(),
                session: session_id.into(),
                worker: None,
                turn: None,
            },
            true,
        );
        let text =
            crate::review_receipt_for_scope(&store, &db, &session_pinned, "json", None).unwrap();
        let receipt: serde_json::Value = serde_json::from_str(&text).unwrap();
        let observations = receipt["observations"].as_array().unwrap();
        assert_eq!(observations.len(), 2);
        assert!(observations.iter().all(|row| row["revision"] == 1));
        assert!(
            observations
                .iter()
                .all(|row| row["observation"]["result"] == "passed")
        );
        assert!(
            observations
                .iter()
                .all(|row| row["event_id"] != "check-moved-session")
        );
        assert_eq!(receipt["coverage"]["historical"], false);

        let WorkResult::ReviewExcerpts { items, .. } = execute(
            &store,
            &db,
            WorkCommand::ReviewExcerpts(session_pinned.clone()),
        )
        .unwrap() else {
            panic!("expected review excerpts");
        };
        assert_eq!(items.len(), 2);
        assert!(
            items
                .iter()
                .all(|item| item.kind == "check" && item.label.starts_with("PASSED"))
        );
        assert!(items.iter().all(|item| item.source.contains("revision 1")));

        let export = directory.join("receipt");
        let exported = crate::review_receipt_for_scope(
            &store,
            &db,
            &session_pinned,
            "markdown",
            Some(export.to_str().unwrap()),
        )
        .unwrap();
        assert!(exported.contains("PASSED · test"));
        assert!(!exported.contains("FAILED · test"));
        let markdown = std::fs::read_to_string(export.join("review.md")).unwrap();
        assert!(markdown.contains("PASSED · test"));
        assert!(!markdown.contains("FAILED · test"));

        let turn_page = load_workspace_history(
            &mut app,
            &store,
            &db,
            HistorySelection::TurnReview(Box::new(agenturm_ui::RecordedTurn {
                harness_id: source.into(),
                session_id: session_id.into(),
                worker_id: None,
                turn_id: turn_id.into(),
                snapshot_id: sessions.snapshot_id,
                observed_at_unix_ns: 0,
                lifecycle: None,
            })),
            None,
            false,
        )
        .unwrap();
        assert_eq!(turn_page.snapshot.observations.len(), 1);
        assert_eq!(
            turn_page.snapshot.observations[0].event_id,
            "check-corrected"
        );
        assert_eq!(turn_page.snapshot.observations[0].revision, 1);
        let turn_pinned = pin(
            &turn_page,
            WorkAnchor {
                source: source.into(),
                session: session_id.into(),
                worker: None,
                turn: Some(turn_id.into()),
            },
            false,
        );
        let text =
            crate::review_receipt_for_scope(&store, &db, &turn_pinned, "json", None).unwrap();
        let receipt: serde_json::Value = serde_json::from_str(&text).unwrap();
        let observations = receipt["observations"].as_array().unwrap();
        assert_eq!(observations.len(), 1);
        assert_eq!(observations[0]["event_id"], "check-corrected");
        assert_eq!(observations[0]["revision"], 1);
        assert_eq!(observations[0]["observation"]["result"], "passed");
        drop(store);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn worker_prompt_scope_reaches_the_exact_scoped_reader() {
        let anchor = WorkAnchor {
            source: "harness.fixture".into(),
            session: "main-session".into(),
            worker: Some("worker-a".into()),
            turn: Some("turn-a".into()),
        };
        let result = prompt_history_with(anchor, None, |owner, cursor| {
            assert_eq!(owner.worker.as_deref(), Some("worker-a"));
            assert!(cursor.is_none());
            Ok(crate::prompt_history::scoped_window(
                vec![crate::content_preview::PromptReference {
                    event_id: "worker-a-event".into(),
                    revision: 0,
                    turn_id: "turn-a".into(),
                    observed_at_unix_ns: 1,
                    snapshot_id: Some(9.into()),
                    history_identity: Some("history".into()),
                }],
                owner.turn.as_deref(),
                cursor,
                crate::prompt_history::DEFAULT_PROMPT_PAGE,
            ))
        });
        let WorkResult::PromptHistory(page) = result else {
            panic!("typed prompt result");
        };
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].anchor.worker.as_deref(), Some("worker-a"));
    }

    #[test]
    fn local_and_broker_prompt_policy_share_exact_turn_cap_cursor_and_stale_checks() {
        let anchor = WorkAnchor {
            source: "harness.fixture".into(),
            session: "session".into(),
            worker: None,
            turn: Some("exact-turn".into()),
        };
        let references = |snapshot: u64| {
            (0..256)
                .map(|index| crate::content_preview::PromptReference {
                    event_id: format!("event-{index:04}"),
                    revision: 0,
                    turn_id: if index < 200 {
                        "exact-turn"
                    } else {
                        "other-turn"
                    }
                    .into(),
                    observed_at_unix_ns: index,
                    snapshot_id: Some(snapshot.into()),
                    history_identity: Some("history".into()),
                })
                .collect()
        };
        let load =
            |snapshot, owner: &WorkAnchor, cursor: Option<&crate::prompt_history::PromptCursor>| {
                Ok(crate::prompt_history::scoped_window(
                    references(snapshot),
                    owner.turn.as_deref(),
                    cursor,
                    100,
                ))
            };
        let WorkResult::PromptHistory(first) =
            prompt_history_with(anchor.clone(), None, |owner, cursor| load(9, owner, cursor))
        else {
            panic!("page");
        };
        assert_eq!(first.entries.len(), 100);
        assert_eq!(first.retained, 200);
        assert!(!first.limited);
        assert!(
            first
                .entries
                .iter()
                .all(|row| row.anchor.turn.as_deref() == Some("exact-turn"))
        );
        let before = first.older.unwrap();
        let WorkResult::PromptHistory(second) =
            prompt_history_with(anchor.clone(), Some(before.clone()), |owner, cursor| {
                load(9, owner, cursor)
            })
        else {
            panic!("page");
        };
        assert_eq!(second.entries.len(), 100);
        assert!(second.older.is_none());
        assert!(second.entries.iter().all(|row| {
            !first
                .entries
                .iter()
                .any(|prior| prior.event_id == row.event_id)
        }));
        let WorkResult::PromptHistory(stale) =
            prompt_history_with(anchor.clone(), Some(before), |owner, cursor| {
                load(10, owner, cursor)
            })
        else {
            panic!("page");
        };
        assert!(matches!(
            stale.availability,
            agenturm_ui::PromptAvailability::Stale(_)
        ));
        assert!(stale.entries.is_empty());
        let WorkResult::PromptHistory(denied) = prompt_history_with(anchor, None, |_, _| {
            Err(crate::prompt_history::PromptHistoryError::Denied(
                "Grant revoked".into(),
            ))
        }) else {
            panic!("page");
        };
        assert!(matches!(
            denied.availability,
            agenturm_ui::PromptAvailability::Denied(_)
        ));
    }

    #[test]
    fn a_stale_cockpit_task_cannot_overwrite_an_intervening_cli_edit() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "agenturm-cockpit-task-cas-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&directory).unwrap();
        let database = directory.join("history.sqlite");
        let store = Store::open_collector(&database).unwrap();
        let ledger = WorkspaceLedger::open(&database).unwrap();
        let task = ledger.create_task(None, "Initial", "Initial note").unwrap();
        let updated = ledger
            .update_task_fields(
                task.id,
                Some("CLI edit"),
                Some("Retain this note"),
                None,
                Some(task.revision),
            )
            .unwrap()
            .unwrap();
        let stale_save = execute(
            &store,
            &database,
            WorkCommand::SaveTask {
                id: Some(task.id),
                revision: Some(task.revision),
                anchor: None,
                title: "Stale form".into(),
                note: "Stale note".into(),
            },
        );
        assert!(stale_save.is_err());
        assert!(
            execute(
                &store,
                &database,
                WorkCommand::CompleteTask {
                    id: task.id,
                    revision: task.revision,
                    completed: true,
                }
            )
            .is_err()
        );
        let current = ledger.task(task.id).unwrap().unwrap();
        assert_eq!(current.title, "CLI edit");
        assert_eq!(current.note, "Retain this note");
        assert!(!current.completed);
        assert_eq!(current.revision, updated.revision);
        execute(
            &store,
            &database,
            WorkCommand::CompleteTask {
                id: task.id,
                revision: current.revision,
                completed: true,
            },
        )
        .unwrap();
        assert!(ledger.task(task.id).unwrap().unwrap().completed);
        drop(ledger);
        drop(store);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn native_handoff_is_bound_to_the_configured_plugin_and_exact_current_occurrence() {
        use agenturm_kernel::ObservationStore;

        let dir = scratch("verified-native-handoff");
        let db = dir.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let bundled = "fixture.opaque-source";
        let independent = "harness.codex.independent";
        let entry = |source: &str, event: &str, turn: &str, worker: Option<&str>, revision, at| {
            let mut identity = ObservationIdentity::session("synthetic-handoff-session-22");
            identity.turn_id = Some(turn.into());
            identity.worker_id = worker.map(str::to_owned);
            Observation {
                harness_id: ExtensionId::parse(source).unwrap(),
                event_id: event.into(),
                revision,
                identity,
                observed_at_unix_ns: at,
                kind: ObservationKind::Lifecycle {
                    state: "paused".into(),
                    reason_code: Some("codex_approval_request".into()),
                },
            }
        };
        store
            .commit(
                bundled,
                None,
                "one",
                &[
                    entry(bundled, "first", "turn-a", None, 0, 10),
                    entry(bundled, "second", "turn-b", None, 0, 20),
                    entry(bundled, "worker", "turn-a", Some("worker-a"), 0, 30),
                ],
            )
            .unwrap();
        store
            .commit(
                independent,
                None,
                "one",
                &[entry(independent, "first", "turn-a", None, 0, 40)],
            )
            .unwrap();
        let independent_plugin = "fixture.independent-adapter";
        let plugins = [
            (agenturm_runtime::CODEX_PLUGIN_ID, "codex-adapter"),
            (independent_plugin, "independent-adapter"),
        ]
        .map(|(plugin_id, adapter)| {
            std::fs::write(dir.join(adapter), b"adapter-artifact").unwrap();
            serde_json::json!({
                "plugin_id": plugin_id,
                "adapter": adapter,
                "sha256": "2de1f3a1752dc35308e48cde8ee2e146620d022fa0974ffbd4acf078bcb665f0",
                "protocol": 1,
                "features": ["source-adapter/1", "configured-root/1"]
            })
        });
        std::fs::write(
            dir.join("plugins.json"),
            serde_json::json!({
                "version": 1, "plugins": plugins
            })
            .to_string(),
        )
        .unwrap();
        let config = dir.join("sources.json");
        std::fs::write(
            &config,
            serde_json::json!({
                "version": 2,
                "plugin_host": "host",
                "plugin_catalog": "plugins.json",
                "sources": [
                    {"source_id": bundled, "plugin_id": agenturm_runtime::CODEX_PLUGIN_ID,
                     "source_root": "codex.jsonl"},
                    {"source_id": independent, "plugin_id": independent_plugin,
                     "source_root": "independent.jsonl"}
                ]
            })
            .to_string(),
        )
        .unwrap();
        let authority = crate::native_session_context::sources_from_config(&config).unwrap();
        let stop = std::sync::atomic::AtomicBool::new(false);
        let run =
            |store: &Store, command, sources| super::execute(store, &db, command, sources, &stop);
        let offer = |store: &Store, item: &RequestEntry, sources| {
            let WorkResult::RequestActions { request, actions } = run(
                store,
                WorkCommand::RequestActions(Box::new(item.clone())),
                sources,
            )
            .unwrap() else {
                panic!("expected exact request actions");
            };
            assert_eq!(request.as_ref(), item);
            actions
        };
        let pending = pending_requests(&store, None, None).unwrap().0;
        let select = |source: &str, event: &str| {
            pending
                .iter()
                .find(|item| item.owner.source == source && item.event_id == event)
                .unwrap()
                .clone()
        };
        let first = select(bundled, "first");
        let second = select(bundled, "second");
        let fixture = select(independent, "first");
        let worker = select(bundled, "worker");
        let mut unknown = first.clone();
        unknown.proof.history_identity = None;
        let mut wrong_turn = first.clone();
        wrong_turn.owner.turn.clone_from(&second.owner.turn);
        for item in [&fixture, &worker, &unknown, &wrong_turn] {
            let actions = offer(&store, item, Some(&authority));
            assert!(!actions.locate && !actions.copy_resume && actions.launch_label.is_none());
            assert!(run(&store, WorkCommand::Locate(item.clone()), Some(&authority)).is_err());
            assert!(
                run(
                    &store,
                    WorkCommand::WorkflowResume(item.clone()),
                    Some(&authority)
                )
                .is_err()
            );
        }
        assert!(!offer(&store, &first, None).copy_resume);
        let mut ambiguous = authority.clone();
        ambiguous.sources.push(authority.sources[0].clone());
        let actions = offer(&store, &first, Some(&ambiguous));
        assert!(!actions.locate && !actions.copy_resume && actions.launch_label.is_none());
        let offered = offer(&store, &first, Some(&authority));
        assert!(offered.copy_resume);
        if !offered.locate {
            assert_eq!(offered.launch_label.as_deref(), Some("Codex"));
        }
        let WorkResult::WorkflowResume(receipt) = run(
            &store,
            WorkCommand::WorkflowResume(first.clone()),
            Some(&authority),
        )
        .unwrap() else {
            panic!("expected verified resume receipt");
        };
        assert_eq!(receipt.request, first);
        assert_eq!(receipt.runtime, agenturm_ui::ResumeRuntime::Codex);

        store
            .commit(
                bundled,
                Some("one"),
                "two",
                &[entry(bundled, "first", "turn-a", None, 1, 10)],
            )
            .unwrap();
        let stale = offer(&store, &first, Some(&authority));
        assert!(!stale.locate && !stale.copy_resume && stale.launch_label.is_none());
        assert!(run(&store, WorkCommand::Locate(first.clone()), Some(&authority)).is_err());
        assert!(run(&store, WorkCommand::WorkflowResume(first), Some(&authority)).is_err());
        assert!(offer(&store, &second, Some(&authority)).copy_resume);

        store.prune_observations_before(15).unwrap();
        let expired = offer(&store, &second, Some(&authority));
        assert!(!expired.locate && !expired.copy_resume && expired.launch_label.is_none());
        let fresh = pending_requests(&store, None, None)
            .unwrap()
            .0
            .into_iter()
            .find(|item| item.owner.source == bundled && item.event_id == "second")
            .unwrap();
        assert!(offer(&store, &fresh, Some(&authority)).copy_resume);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn seen_uses_scoped_current_request_and_preserves_pending_lifecycle() {
        use agenturm_kernel::ObservationStore;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "agenturm-exact-seen-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let db = dir.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let entry = |source: &str, worker: &str, event: &str, revision, at, state: &str| {
            let mut identity = ObservationIdentity::session("same-session");
            identity.worker_id = Some(worker.into());
            identity.turn_id = Some("recorded-turn".into());
            Observation {
                harness_id: ExtensionId::parse(source).unwrap(),
                event_id: event.into(),
                revision,
                identity,
                observed_at_unix_ns: at,
                kind: ObservationKind::Lifecycle {
                    state: state.into(),
                    reason_code: (state == "paused").then(|| "codex_approval_request".into()),
                },
            }
        };
        let main = "harness.codex";
        let sibling = "harness.sibling";
        store
            .commit(
                main,
                None,
                "one",
                &[
                    entry(main, "worker-a", "approval-a", 0, 10, "paused"),
                    entry(main, "worker-b", "approval-b", 0, 11, "paused"),
                ],
            )
            .unwrap();
        store
            .commit(
                sibling,
                None,
                "one",
                &[entry(sibling, "worker-a", "approval-a", 0, 12, "paused")],
            )
            .unwrap();
        let catalog = super::super::load_session_catalog(&store, &db, None).unwrap();
        let selected = catalog
            .sessions
            .into_iter()
            .find(|row| row.harness_id == main)
            .unwrap();
        assert_eq!(selected.pending_requests.len(), 2);
        let WorkResult::AttentionRequests(choices) =
            execute(&store, &db, WorkCommand::SessionAttention(selected.clone())).unwrap()
        else {
            panic!("multiple workers require a chooser")
        };
        assert_eq!(choices.len(), 2);
        assert!(
            choices
                .iter()
                .all(|item| item.owner.source == main && !item.seen)
        );
        assert!(
            pending_requests_with_seen(&store, &WorkspaceLedger::open(&db).unwrap())
                .unwrap()
                .0
                .iter()
                .all(|item| !item.seen)
        );
        let approved = choices
            .into_iter()
            .find(|item| item.event_id == "approval-a")
            .unwrap();
        assert!(matches!(
            execute(&store, &db, WorkCommand::Seen(approved.clone())),
            Ok(WorkResult::Seen(_))
        ));
        let ledger = WorkspaceLedger::open(&db).unwrap();
        let pending = pending_requests_with_seen(&store, &ledger).unwrap().0;
        assert_eq!(
            pending.len(),
            3,
            "a seen receipt does not resolve the request"
        );
        assert!(
            pending.iter().any(|item| item.owner.source == main
                && item.event_id == "approval-a"
                && item.seen)
        );
        assert!(pending.iter().any(|item| item.owner.source == sibling
            && item.event_id == "approval-a"
            && !item.seen));

        store
            .commit(
                main,
                Some("one"),
                "two",
                &[entry(main, "worker-a", "approval-a", 1, 10, "paused")],
            )
            .unwrap();
        assert!(execute(&store, &db, WorkCommand::Seen(approved)).is_err());
        let pending = pending_requests_with_seen(&store, &ledger).unwrap().0;
        let revised = pending
            .into_iter()
            .find(|item| item.owner.source == main && item.event_id == "approval-a")
            .unwrap();
        assert_eq!(revised.revision, 1);
        assert!(!revised.seen);

        let archive = dir.join("backup");
        let restored_dir = dir.join("restored");
        Store::backup_workspace_bundle(&db, &archive).unwrap();
        Store::restore_workspace_bundle(&archive, &restored_dir).unwrap();
        let restored_path = restored_dir.join("history.sqlite");
        let restored = Store::open_read_only(&restored_path).unwrap();
        assert_eq!(
            restored.history_identity().unwrap(),
            store.history_identity().unwrap()
        );
        assert!(
            execute(
                &restored,
                &restored_path,
                WorkCommand::Seen(revised.clone())
            )
            .is_err()
        );
        assert!(
            execute(
                &restored,
                &restored_path,
                WorkCommand::SessionAttention(selected)
            )
            .is_err()
        );

        store
            .commit(
                main,
                Some("two"),
                "three",
                &[entry(main, "worker-a", "continued", 0, 20, "running")],
            )
            .unwrap();
        assert!(execute(&store, &db, WorkCommand::Seen(revised)).is_err());
        let pending = pending_requests_with_seen(&store, &ledger).unwrap().0;
        assert!(
            !pending
                .iter()
                .any(|item| item.owner.source == main && item.event_id == "approval-a")
        );
        drop(restored);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn review_decision_notes_are_bound_to_the_exact_evidence_version() {
        use agenturm_kernel::ObservationStore;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "agenturm-review-notes-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&dir).unwrap();
        let db = dir.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let mut identity = ObservationIdentity::session("same-session");
        identity.turn_id = Some("recorded-turn".into());
        let observation = |event: &str, at: u64| Observation {
            harness_id: ExtensionId::parse("harness.codex").unwrap(),
            event_id: event.into(),
            revision: 0,
            identity: identity.clone(),
            observed_at_unix_ns: at,
            kind: ObservationKind::Message {
                role: "user".into(),
            },
        };
        store
            .commit("harness.codex", None, "one", &[observation("check", 10)])
            .unwrap();
        let catalog = super::super::load_session_catalog(&store, &db, None).unwrap();
        let session = catalog
            .sessions
            .into_iter()
            .find(|row| row.session_id == "same-session")
            .unwrap();
        let WorkResult::ReviewNotes { items, .. } =
            execute(&store, &db, WorkCommand::ReviewNotes(session.clone())).unwrap()
        else {
            panic!("review notes page")
        };
        assert!(items.is_empty());
        let WorkResult::ReviewNotes {
            items,
            session: saved,
        } = execute(
            &store,
            &db,
            WorkCommand::SaveReviewNote {
                session: session.clone(),
                note: "Checks pass on the recorded evidence".into(),
            },
        )
        .unwrap()
        else {
            panic!("saved review notes page")
        };
        assert_eq!(saved.review_version, session.review_version);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].version, session.review_version);
        assert_eq!(items[0].note, "Checks pass on the recorded evidence");

        // A later admitted event changes the receipt version for the session.
        store
            .commit(
                "harness.codex",
                Some("one"),
                "two",
                &[observation("later-check", 11)],
            )
            .unwrap();
        let catalog = super::super::load_session_catalog(&store, &db, None).unwrap();
        let newer = catalog
            .sessions
            .into_iter()
            .find(|row| row.session_id == "same-session")
            .unwrap();
        assert_ne!(newer.review_version, session.review_version);
        let newer_version = newer.review_version;
        let WorkResult::ReviewNotes { items, .. } =
            execute(&store, &db, WorkCommand::ReviewNotes(newer)).unwrap()
        else {
            panic!("review notes page")
        };
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].version, session.review_version);
        assert_ne!(items[0].version, newer_version);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn workflow_requires_an_exact_pending_state_and_applies_lifecycle_corrections() {
        let proof = RequestProof {
            snapshot_id: 1.into(),
            history_identity: None,
        };
        let row = |event: &str,
                   revision,
                   timestamp,
                   worker: Option<&str>,
                   state: &str,
                   reason: Option<&str>| {
            let mut identity = ObservationIdentity::session("session");
            identity.turn_id = Some("turn".into());
            identity.worker_id = worker.map(str::to_owned);
            Observation {
                harness_id: ExtensionId::parse("harness.codex").unwrap(),
                event_id: event.into(),
                revision,
                identity,
                observed_at_unix_ns: timestamp,
                kind: ObservationKind::Lifecycle {
                    state: state.into(),
                    reason_code: reason.map(str::to_owned),
                },
            }
        };
        let waiting = |event: &str, worker| {
            row(
                event,
                0,
                100,
                worker,
                "paused",
                Some("codex_approval_request"),
            )
        };
        let rows = [
            waiting("main", None),
            waiting("worker", Some("worker-a")),
            waiting("other", Some("worker-b")),
            row("main", 1, 90, None, "running", None),
            row("resumed", 0, 111, Some("worker-a"), "running", None),
        ];
        let pending = project_requests(&rows, &proof);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].event_id, "other");
        assert_eq!(pending[0].owner.worker.as_deref(), Some("worker-b"));

        let earlier = row("codex:rollout:99:lifecycle", 0, 100, None, "running", None);
        let request = waiting("codex:rollout:100:lifecycle", None);
        let resumed = row(
            "codex:rollout:1000:lifecycle",
            0,
            100,
            None,
            "running",
            None,
        );
        assert_eq!(
            project_requests(&[request.clone(), earlier.clone()], &proof)[0].event_id,
            request.event_id
        );
        assert!(project_requests(&[resumed, earlier, request], &proof).is_empty());
    }

    #[test]
    fn finding_source_grant_denial_maps_to_permission_required_notice() {
        assert_eq!(
            finding_source_error(agenturm_store::StoreError::StaleContentGrant),
            agenturm_ui::FINDING_PERMISSION_REQUIRED
        );
        assert_ne!(
            finding_source_error(agenturm_store::StoreError::SnapshotReplaced),
            agenturm_ui::FINDING_PERMISSION_REQUIRED
        );
    }

    #[test]
    fn cockpit_workflows_tasks_include_next_step_and_unlink_affects_only_one_run() {
        use agenturm_kernel::ObservationStore;
        let directory = scratch("task-unlink");
        let db = directory.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let source = "harness.fixture";
        let observation = |id: &str| Observation {
            harness_id: ExtensionId::parse(source).unwrap(),
            event_id: id.into(),
            revision: 0,
            identity: ObservationIdentity::session(id),
            observed_at_unix_ns: 1,
            kind: ObservationKind::Message {
                role: "user".into(),
            },
        };
        store
            .commit(
                source,
                None,
                "seed",
                &[observation("run-a"), observation("run-b")],
            )
            .unwrap();
        let ledger = store.workspace_ledger(&db).unwrap();
        let anchor = |session: &str| WorkspaceAnchor {
            harness_id: ExtensionId::parse(source).unwrap(),
            session_id: session.into(),
            worker_id: None,
            turn_id: None,
        };
        let first = ledger
            .create_task(Some(&anchor("run-a")), "Checkout review", "first task")
            .unwrap();
        let second = ledger
            .create_task(Some(&anchor("run-b")), "Checkout review", "second task")
            .unwrap();
        ledger.link_task(first.id, &anchor("run-b")).unwrap();
        ledger
            .update_task_brief(
                first.id,
                &TaskBriefUpdate {
                    next_action: Some("Finish the regression checks".into()),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        let WorkResult::TaskPage {
            items,
            next_actions,
            ..
        } = execute(&store, &db, WorkCommand::Tasks(None)).unwrap()
        else {
            panic!("expected task page");
        };
        assert_eq!(items.len(), 2, "duplicate names stay distinct by id");
        assert_ne!(items[0].id, items[1].id);
        assert_eq!(items[0].title, items[1].title);
        assert!(
            next_actions
                .iter()
                .any(|(id, next)| { *id == first.id && next == "Finish the regression checks" })
        );
        assert!(
            !next_actions.iter().any(|(id, _)| *id == second.id),
            "an empty brief next_action is omitted rather than fabricated"
        );

        let WorkResult::TaskLinks { items: links, .. } = execute(
            &store,
            &db,
            WorkCommand::UnlinkTask {
                id: first.id,
                anchor: from_store(anchor("run-a")),
            },
        )
        .unwrap() else {
            panic!("expected links");
        };
        assert_eq!(
            links
                .iter()
                .map(|item| (item.source.as_str(), item.session.as_str()))
                .collect::<Vec<_>>(),
            vec![(source, "run-b")],
            "unlink removes exactly one selected run and leaves the other link"
        );
        let other = ledger.task(second.id).unwrap().unwrap();
        assert_eq!(other.title, "Checkout review");
        assert_eq!(
            ledger.task(first.id).unwrap().unwrap().title,
            "Checkout review"
        );
        drop(ledger);
        drop(store);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn cockpit_workflows_closed_request_refuses_locate_resume_and_actions() {
        use agenturm_kernel::ObservationStore;
        let directory = scratch("closed-request");
        let db = directory.join("history.sqlite");
        let mut store = Store::open_collector(&db).unwrap();
        let source = ExtensionId::parse("harness.codex.fixture").unwrap();
        let event = |id: &str, at: u64, state: &str, reason: Option<&str>| Observation {
            harness_id: source.clone(),
            identity: ObservationIdentity::session("session-a"),
            event_id: id.into(),
            revision: 0,
            observed_at_unix_ns: at,
            kind: ObservationKind::Lifecycle {
                state: state.into(),
                reason_code: reason.map(str::to_owned),
            },
        };
        store
            .commit(
                source.as_str(),
                None,
                "a",
                &[event(
                    "paused",
                    10,
                    "paused",
                    Some("codex_approval_request"),
                )],
            )
            .unwrap();
        let request = pending_requests(&store, None, None).unwrap().0.remove(0);
        assert_eq!(request.owner.session, "session-a");
        let actions = execute(
            &store,
            &db,
            WorkCommand::RequestActions(Box::new(request.clone())),
        )
        .unwrap();
        let WorkResult::RequestActions { actions, .. } = actions else {
            panic!("expected actions");
        };
        assert!(!actions.locate && !actions.copy_resume);
        // While recorded as pending the route still needs verified source
        // authority, so an unconfigured host never fabricates a target.
        assert!(execute(&store, &db, WorkCommand::Locate(request.clone())).is_err());
        assert!(execute(&store, &db, WorkCommand::WorkflowResume(request.clone())).is_err());

        // Recording resolution closes the request; stale bound actions are
        // re-verified against current history before locate or resume.
        store
            .commit(
                source.as_str(),
                Some("a"),
                "b",
                &[
                    event("running", 11, "running", None),
                    Observation {
                        harness_id: source.clone(),
                        identity: ObservationIdentity::session("session-a"),
                        event_id: "paused".into(),
                        revision: 1,
                        observed_at_unix_ns: 12,
                        kind: ObservationKind::Lifecycle {
                            state: "completed".into(),
                            reason_code: None,
                        },
                    },
                ],
            )
            .unwrap();
        let error = verify_current_request(&store, &request).unwrap_err();
        assert!(
            error.contains("no longer pending") || error.contains("changed"),
            "closed request must be rejected before any route action, got: {error}"
        );
        for command in [
            WorkCommand::Locate(request.clone()),
            WorkCommand::WorkflowResume(request.clone()),
        ] {
            assert!(
                execute(&store, &db, command).is_err(),
                "closed or unconfigured request must not produce a route action"
            );
        }
        let WorkResult::RequestActions { actions, .. } =
            execute(&store, &db, WorkCommand::RequestActions(Box::new(request))).unwrap()
        else {
            panic!("expected actions");
        };
        assert!(!actions.locate && !actions.copy_resume);
        drop(store);
        std::fs::remove_dir_all(directory).unwrap();
    }
}
