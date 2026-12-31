//! Session presentation. The shared header already identifies the task and runtime.
use agenturm_kernel::{ExtensionId, MetricRow, Snapshot};
use agenturm_ui::{ProjectOrigin, RecordedSession};

pub(super) fn add_context(snapshot: &mut Snapshot, pane: &ExtensionId, session: &RecordedSession) {
    let Some(pane) = snapshot.panes.get_mut(pane) else {
        return;
    };
    // The inspector owns the action legend. Lead with requests and failures.
    pane.rows.retain(|row| row.label != "Open");
    if let Some(activity) = session
        .native_context
        .as_ref()
        .and_then(|c| c.last_activity.as_deref())
        && !activity.is_empty()
        && !pane
            .rows
            .iter()
            .any(|r| r.value == activity || r.label == "Reported edits")
    {
        pane.rows.push(MetricRow {
            label: "Last recorded activity".into(),
            value: activity.into(),
        });
    }
}

pub(super) fn summarize_details(
    snapshot: &mut Snapshot,
    pane: &ExtensionId,
    session: &RecordedSession,
) -> Option<Vec<MetricRow>> {
    let pane = snapshot.panes.get_mut(pane)?;
    let references = std::mem::take(&mut pane.rows);
    let mut add = |label: &str, value: &str| {
        if !value.trim().is_empty() {
            pane.rows.push(MetricRow {
                label: label.into(),
                value: value.into(),
            });
        }
    };
    add(
        "Scope",
        if session.worker_id.is_some() {
            "Selected worker"
        } else {
            "Selected session"
        },
    );
    if let Some(path) = session.project_path.as_deref() {
        add("Project", path);
        if let Some(origin) = session.project_origin {
            add(
                "Workspace source",
                match origin {
                    ProjectOrigin::OperatorTaskWorkspace => "Operator task",
                    ProjectOrigin::NativeRecordedWorkspace => "Native session",
                },
            );
        }
    }
    if let Some(context) = &session.native_context {
        for (label, value) in [
            ("Agent", context.agent_name.as_deref()),
            ("Role", context.agent_role.as_deref()),
            ("Model provider", context.model_provider.as_deref()),
        ] {
            if let Some(value) = value {
                add(label, value);
            }
        }
    }
    add(
        "Updated",
        &agenturm_ui::time_format::timestamp(session.updated_at_unix_ns),
    );
    let scoped = snapshot.observations.iter().filter(|row| {
        row.harness_id.as_str() == session.harness_id
            && row.identity.session_id.as_deref() == Some(session.session_id.as_str())
            && session
                .worker_id
                .as_ref()
                .is_none_or(|_| row.identity.worker_id == session.worker_id)
    });
    add(
        "History",
        &format!(
            "{} observations loaded{}",
            scoped.clone().count(),
            if snapshot.observations_truncated {
                " · earlier activity available"
            } else {
                ""
            }
        ),
    );
    let turns = scoped
        .filter_map(|row| Some((&row.identity.worker_id, row.identity.turn_id.as_ref()?)))
        .collect::<std::collections::BTreeSet<_>>();
    if !turns.is_empty() {
        add("Turns on page", &turns.len().to_string());
    }
    add(
        "Review",
        if !session.review_status_known {
            "Unknown"
        } else if session.reviewed {
            "Reviewed"
        } else {
            "Not reviewed"
        },
    );
    if !session.pending_requests.is_empty() {
        add(
            "Pending requests",
            &session.pending_requests.len().to_string(),
        );
    }
    Some(references)
}
