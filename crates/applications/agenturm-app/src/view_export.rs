//! Export the metadata a reader has already loaded, without rereading sources.
use agenturm_ui::{LoadedView, WorkResult};
use std::path::Path;

pub(super) fn export(document: &LoadedView, directory: &str) -> Result<WorkResult, String> {
    let text = document.plain_text()?;
    let markdown = format!(
        "# Loaded view\n\n{}",
        text.lines()
            .map(|line| format!("    {line}\n"))
            .collect::<String>()
    );
    let html = format!(
        "<!doctype html><html lang=\"en\"><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>Agenturm loaded view</title><style>\
         :root{{color-scheme:light dark}}body{{font:16px/1.6 system-ui;margin:2rem auto;\
         padding:0 1rem;max-width:70rem}}pre{{white-space:pre-wrap;overflow-wrap:anywhere;\
         background:light-dark(#f2f0eb,#191822);padding:1rem;border-radius:.5rem}}\
         </style><h1>Loaded view</h1><pre>{}</pre></html>",
        escape_html(&text)
    );
    let json = serde_json::to_string_pretty(&serde_json::json!({
        "format": "agenturm.loaded-view/1",
        "coverage": if document.truncated { "partial_loaded_page" } else { "loaded_page" },
        "evidence_receipt": false,
        "title": document.title,
        "scope": document.scope,
        "rows": document.rows.iter().map(|row| serde_json::json!({
            "label": row.label,
            "value": row.value,
        })).collect::<Vec<_>>(),
        "text": text,
    }))
    .map_err(|_| "Cannot encode loaded view")?;
    let destination = super::handoff_export::export_documents(
        Path::new(directory),
        &[
            ("view.md", &markdown),
            ("view.html", &html),
            ("view.json", &json),
        ],
    )
    .map_err(|error| format!("Cannot export loaded view: {error}"))?;
    Ok(WorkResult::Status(format!(
        "Saved loaded metadata view to {}",
        destination.display()
    )))
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use agenturm_kernel::MetricRow;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn exports_are_private_escaped_and_never_overwrite_a_destination() {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "agenturm-loaded-view-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        let destination = root.join("view export");
        let view = LoadedView {
            title: "Traces".into(),
            scope: "loaded snapshot".into(),
            rows: vec![MetricRow {
                label: "Value".into(),
                value: "<script>alert('fixture')</script>".into(),
            }],
            truncated: true,
        };
        let path = destination.to_str().unwrap();
        assert!(export(&view, path).is_ok());
        let html = std::fs::read_to_string(destination.join("view.html")).unwrap();
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;"));
        let before = std::fs::read(destination.join("view.json")).unwrap();
        assert!(export(&view, path).is_err());
        assert_eq!(
            before,
            std::fs::read(destination.join("view.json")).unwrap()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&destination)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn exported_loaded_view_rows_hide_worker_permission_capability_and_target() {
        use agenturm_kernel::permission::{
            PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
        };
        use agenturm_kernel::{
            ExtensionId, Observation, ObservationIdentity, ObservationKind, Snapshot,
        };
        const SECRET: &str = "private-worker-command-output";
        const MAIN_CAPABILITY: &str = "main-control-capability";
        const MAIN_TARGET: &str = "./main-control-target/";
        let permission =
            |sequence: u64, worker: Option<&str>, capability: &str, target: &str| Observation {
                harness_id: ExtensionId::parse("harness.codex").unwrap(),
                event_id: format!("event-{sequence}"),
                revision: 0,
                identity: ObservationIdentity {
                    worker_id: worker.map(str::to_owned),
                    turn_id: Some("turn-1".into()),
                    ..ObservationIdentity::session("session-a")
                },
                observed_at_unix_ns: sequence * 1_000_000_000,
                kind: ObservationKind::PermissionDecision(PermissionDecision {
                    request_id: None,
                    decision: PermissionDecisionKind::Allowed,
                    capability: capability.into(),
                    target: target.into(),
                    scope: PermissionScope::Once,
                    origin: PermissionOrigin::User,
                }),
            };
        let mut snapshot = Snapshot {
            observations: vec![
                permission(1, Some("worker-a"), SECRET, &format!("./{SECRET}/")),
                permission(2, None, MAIN_CAPABILITY, MAIN_TARGET),
            ],
            ..Default::default()
        };
        let panes = crate::session_evidence::add_workspace_panes(&mut snapshot);
        let view = LoadedView {
            title: "Work log".into(),
            scope: "loaded snapshot".into(),
            rows: snapshot.panes[&panes.activity].rows.clone(),
            truncated: false,
        };

        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "agenturm-loaded-view-permission-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        let destination = root.join("view export");
        assert!(export(&view, destination.to_str().unwrap()).is_ok());
        for file in ["view.md", "view.html", "view.json"] {
            let exported = std::fs::read_to_string(destination.join(file)).unwrap();
            assert!(
                !exported.contains(SECRET),
                "{file} leaked worker permission capability/target"
            );
            assert!(exported.contains("Permission allowed · once"));
            assert!(exported.contains(MAIN_CAPABILITY));
            assert!(exported.contains(MAIN_TARGET));
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn exported_loaded_view_panes_do_not_disclose_host_sample_fields_without_grant() {
        use agenturm_kernel::permission::{
            PermissionDecision, PermissionDecisionKind, PermissionOrigin, PermissionScope,
        };
        use agenturm_kernel::{
            ExtensionId, HostProcess, HostRuntime, HostSample, Observation, ObservationIdentity,
            ObservationKind, Snapshot,
        };
        const BOOT_ID: &str = "12345678-1234-1234-1234-123456789abc";
        const HOSTNAME: &str = "privacy-host";
        const CWD_BASENAME: &str = "privacy-project";
        let sample = HostSample {
            boot_id: BOOT_ID.into(),
            hostname: Some(HOSTNAME.into()),
            platform: None,
            clock_ticks_per_second: None,
            cpu: None,
            load_1m_milli: None,
            load_5m_milli: None,
            load_15m_milli: None,
            memory_total_bytes: None,
            memory_available_bytes: None,
            disk_free_bytes: None,
            disk_total_bytes: None,
            processes: vec![HostProcess {
                pid: 42,
                parent_pid: Some(1),
                start_ticks: 10,
                runtime: HostRuntime::Codex,
                state: None,
                resident_bytes: Some(4096),
                user_ticks: None,
                system_ticks: None,
                working_directory_name: Some(CWD_BASENAME.into()),
            }],
            processes_partial: false,
        };
        assert!(sample.is_valid());
        let host = Observation {
            harness_id: ExtensionId::parse("host.privacy").unwrap(),
            event_id: "host-sample-1".into(),
            revision: 0,
            identity: ObservationIdentity::source(),
            observed_at_unix_ns: 1,
            kind: ObservationKind::HostSample(sample),
        };
        let benign = Observation {
            harness_id: ExtensionId::parse("harness.codex").unwrap(),
            event_id: "permission-1".into(),
            revision: 0,
            identity: ObservationIdentity {
                worker_id: None,
                turn_id: Some("turn-1".into()),
                ..ObservationIdentity::session("session-a")
            },
            observed_at_unix_ns: 2_000_000_000,
            kind: ObservationKind::PermissionDecision(PermissionDecision {
                request_id: None,
                decision: PermissionDecisionKind::Allowed,
                capability: "safe-capability".into(),
                target: "safe-target".into(),
                scope: PermissionScope::Once,
                origin: PermissionOrigin::User,
            }),
        };
        let mut snapshot = Snapshot {
            observations: vec![host, benign],
            ..Default::default()
        };
        let panes = crate::session_evidence::add_workspace_panes(&mut snapshot);
        let mut rows = Vec::new();
        for pane in [
            &panes.activity,
            &panes.mcp,
            &panes.findings,
            &panes.operations,
            &panes.usage,
            &panes.traces,
        ] {
            rows.extend(snapshot.panes[pane].rows.clone());
        }
        let view = LoadedView {
            title: "Work log".into(),
            scope: "loaded snapshot".into(),
            rows,
            truncated: false,
        };

        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "agenturm-loaded-view-host-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&root).unwrap();
        let destination = root.join("view export");
        assert!(export(&view, destination.to_str().unwrap()).is_ok());
        for file in ["view.md", "view.html", "view.json"] {
            let exported = std::fs::read_to_string(destination.join(file)).unwrap();
            assert!(
                exported.contains("Permission allowed")
                    && exported.contains("safe-capability")
                    && exported.contains("safe-target"),
                "{file} omitted benign permission row: {exported}"
            );
            for sensitive in [BOOT_ID, HOSTNAME, CWD_BASENAME] {
                assert!(
                    !exported.contains(sensitive),
                    "{file} leaked host sample field {sensitive}"
                );
            }
        }
        std::fs::remove_dir_all(root).unwrap();
    }
}
