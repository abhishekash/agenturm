//! Retained trace selection and current evaluation metadata presentation.

use super::{WorkCommand, WorkInput, visible_text};
use agenturm_kernel::{ExtensionId, ObservationKind, ReadSnapshot, Snapshot, TraceStatus};
use ratatui::crossterm::event::KeyCode;
use ratatui::text::Line;
use std::collections::BTreeMap;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TraceEvaluationEntry {
    pub source_id: ExtensionId,
    pub trace_id: String,
    pub snapshot_id: ReadSnapshot,
    pub observed_ok: usize,
    pub observed_error: usize,
    pub observed_unset: usize,
}

impl TraceEvaluationEntry {
    pub(crate) fn execution(&self) -> String {
        format!(
            "Loaded execution spans · {} OK · {} error · {} unset",
            self.observed_ok, self.observed_error, self.observed_unset
        )
    }
}

pub(crate) fn trace_entries(snapshot: &Snapshot) -> Vec<TraceEvaluationEntry> {
    let mut indices = BTreeMap::new();
    let mut entries: Vec<TraceEvaluationEntry> = Vec::new();
    for row in snapshot.observations.iter().rev() {
        let ObservationKind::TraceSpan(span) = &row.kind else {
            continue;
        };
        if !row.harness_id.as_str().starts_with("otlp.") {
            continue;
        }
        let index = indices
            .entry((&row.harness_id, span.trace_id.as_str()))
            .or_insert_with(|| {
                let index = entries.len();
                entries.push(TraceEvaluationEntry {
                    source_id: row.harness_id.clone(),
                    trace_id: span.trace_id.clone(),
                    snapshot_id: snapshot.history_snapshot_id,
                    observed_ok: 0,
                    observed_error: 0,
                    observed_unset: 0,
                });
                index
            });
        match span.status {
            TraceStatus::Ok => entries[*index].observed_ok += 1,
            TraceStatus::Error => entries[*index].observed_error += 1,
            TraceStatus::Unset => entries[*index].observed_unset += 1,
        }
    }
    entries
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum EvaluationView {
    Revisions { before: Option<u64> },
    SourceSummary { after: Option<String> },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvaluationRead {
    pub trace: TraceEvaluationEntry,
    pub view: EvaluationView,
}

#[derive(Debug)]
pub struct EvaluationRow {
    pub trace_id: String,
    pub revision: u64,
    pub passed: bool,
    pub details: Vec<String>,
    pub private_detail: Option<EvaluationDetailEntry>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EvaluationDetailEntry {
    pub source: ExtensionId,
    pub trace_id: String,
    pub revision: u64,
    pub receipt_id: String,
    pub snapshot_id: ReadSnapshot,
}

#[derive(Debug)]
pub struct EvaluationPage {
    pub request: EvaluationRead,
    pub current_revision: Option<u64>,
    pub rows: Vec<EvaluationRow>,
    pub continuation: Option<EvaluationView>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CriterionVerdict {
    Passed,
    Failed,
    Unknown,
}

impl CriterionVerdict {
    fn label(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Unknown => "verdict unknown",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct Criterion {
    scorer: String,
    verdict: CriterionVerdict,
    /// Exact recorded score text. `None` means the evaluator omitted a score,
    /// which is unknown and distinct from a meaningful zero.
    observed: Option<String>,
}

impl Criterion {
    fn expected_threshold(&self) -> &'static str {
        match self.verdict {
            CriterionVerdict::Passed => "Pass · recorded verdict met it",
            CriterionVerdict::Failed => "Pass · numeric threshold not recorded",
            CriterionVerdict::Unknown => "Not recorded",
        }
    }

    fn observed_label(&self) -> String {
        self.observed
            .clone()
            .unwrap_or_else(|| "Not recorded (unknown)".into())
    }
}

#[derive(Default)]
struct ParsedEvaluation {
    task: Option<String>,
    model: Option<String>,
    criteria: Vec<Criterion>,
    raw_scores: Vec<String>,
    other: Vec<String>,
}

fn parse_evaluation(details: &[String]) -> ParsedEvaluation {
    let mut parsed = ParsedEvaluation::default();
    for line in details {
        if let Some(task) = line.strip_prefix("Task ") {
            let task = task.trim();
            if !task.is_empty() && task != "unknown" {
                parsed.task = Some(task.to_owned());
            }
            continue;
        }
        if let Some(model) = line.strip_prefix("Model ") {
            let model = model.trim();
            if !model.is_empty() && model != "unknown" {
                parsed.model = Some(model.to_owned());
            }
            continue;
        }
        let mut parts = line.rsplitn(3, " · ");
        let (Some(value), Some(verdict), Some(scorer)) = (parts.next(), parts.next(), parts.next())
        else {
            parsed.other.push(line.clone());
            continue;
        };
        let verdict = match verdict {
            "passed" => CriterionVerdict::Passed,
            "failed" => CriterionVerdict::Failed,
            "verdict unknown" => CriterionVerdict::Unknown,
            _ => {
                parsed.other.push(line.clone());
                continue;
            }
        };
        let observed = if value == "score unknown" {
            None
        } else if let Some(score) = value.strip_prefix("score ") {
            let score = score.trim();
            if score.is_empty() {
                parsed.other.push(line.clone());
                continue;
            }
            Some(score.to_owned())
        } else {
            parsed.other.push(line.clone());
            continue;
        };
        if scorer.is_empty() {
            parsed.other.push(line.clone());
            continue;
        }
        parsed.criteria.push(Criterion {
            scorer: scorer.to_owned(),
            verdict,
            observed,
        });
        parsed.raw_scores.push(line.clone());
    }
    parsed
}

fn ordered_criteria(parsed: &ParsedEvaluation, passed: bool) -> Vec<&Criterion> {
    let mut criteria: Vec<&Criterion> = parsed.criteria.iter().collect();
    if !passed {
        criteria.sort_by_key(|criterion| match criterion.verdict {
            CriterionVerdict::Failed => 0,
            CriterionVerdict::Unknown => 1,
            CriterionVerdict::Passed => 2,
        });
    }
    criteria
}

fn criterion_hint(parsed: &ParsedEvaluation, passed: bool) -> Option<&str> {
    ordered_criteria(parsed, passed)
        .first()
        .map(|criterion| criterion.scorer.as_str())
}

impl EvaluationPage {
    pub(super) fn summary(&self) -> bool {
        matches!(self.request.view, EvaluationView::SourceSummary { .. })
    }

    pub(super) fn action(&self, key: KeyCode, selected: usize) -> WorkInput {
        if key == KeyCode::Char('d')
            && let Some(detail) = self
                .rows
                .get(selected)
                .and_then(|row| row.private_detail.as_ref())
        {
            return WorkInput::RevealEvaluation(detail.clone());
        }
        let view = match key {
            KeyCode::Char('s') if !self.summary() => EvaluationView::SourceSummary { after: None },
            KeyCode::Char('r') if self.summary() => EvaluationView::SourceSummary { after: None },
            KeyCode::Char('r') => EvaluationView::Revisions { before: None },
            KeyCode::Char(']') if self.continuation.is_some() => {
                self.continuation.clone().expect("continuation checked")
            }
            KeyCode::Esc => return WorkInput::Close,
            _ => return WorkInput::None,
        };
        WorkInput::Command(WorkCommand::Evaluations(Box::new(EvaluationRead {
            trace: self.request.trace.clone(),
            view,
        })))
    }

    pub(super) fn title(&self) -> &'static str {
        if self.summary() {
            "Source evaluation summary · current"
        } else {
            "Trace evaluations · current metadata"
        }
    }

    pub(super) fn keys(&self, selected: usize) -> &'static str {
        if self
            .rows
            .get(selected)
            .is_some_and(|row| row.private_detail.is_some())
        {
            return match (self.summary(), self.continuation.is_some()) {
                (true, true) => "d private · ] more · Esc revisions",
                (true, false) => "d private · r refresh · Esc revisions",
                (false, true) => "d private · s source · ] more · Esc back",
                (false, false) => "d private · s source · r refresh · Esc back",
            };
        }
        match (self.summary(), self.continuation.is_some()) {
            (true, true) => "] more · PgUp/PgDn detail · Esc revisions",
            (true, false) => "r refresh · PgUp/PgDn detail · Esc revisions",
            (false, true) => "s source · ] more · PgUp/PgDn detail · Esc back",
            (false, false) => "s source · r refresh · PgUp/PgDn detail · Esc back",
        }
    }

    pub(super) fn row_labels(&self) -> Vec<String> {
        self.rows
            .iter()
            .map(|row| {
                let outcome = if row.passed { "Passed" } else { "Failed" };
                let parsed = parse_evaluation(&row.details);
                let criterion = criterion_hint(&parsed, row.passed)
                    .map(|scorer| format!(" · {scorer}"))
                    .unwrap_or_default();
                if self.summary() {
                    format!("{} · {outcome}{criterion}", row.trace_id)
                } else if Some(row.revision) == self.current_revision {
                    format!("{outcome}{criterion} · Current")
                } else {
                    format!("{outcome}{criterion} · Earlier revision")
                }
            })
            .collect()
    }

    pub(super) fn details(&self, selected: usize) -> Vec<Line<'static>> {
        let mut lines = Vec::new();
        if self.summary() {
            let passed = self.rows.iter().filter(|row| row.passed).count();
            let failed = self.rows.len() - passed;
            lines.push(Line::from(format!(
                "Current page · {passed} passed · {failed} failed"
            )));
        }
        if let Some(row) = self.rows.get(selected) {
            let parsed = parse_evaluation(&row.details);
            lines.push(Line::from(format!(
                "Outcome  {}",
                if row.passed { "Passed" } else { "Failed" }
            )));
            let criteria = ordered_criteria(&parsed, row.passed);
            if criteria.is_empty() {
                lines.push(Line::from("Criterion  Not recorded"));
                lines.push(Line::from("Observed result  Not recorded"));
                lines.push(Line::from("Expected threshold  Not recorded"));
            } else {
                for criterion in criteria {
                    let label = if criterion.verdict == CriterionVerdict::Failed {
                        "Failed criterion"
                    } else {
                        "Criterion"
                    };
                    lines.push(Line::from(format!(
                        "{label}  {}",
                        visible_text(&criterion.scorer)
                    )));
                    lines.push(Line::from(format!(
                        "Observed result  {} · verdict {}",
                        visible_text(&criterion.observed_label()),
                        criterion.verdict.label()
                    )));
                    lines.push(Line::from(format!(
                        "Expected threshold  {}",
                        criterion.expected_threshold()
                    )));
                }
            }
            if row.private_detail.is_some() {
                lines.push(Line::from(
                    "Authorized explanation  Available with d · never shown in the list",
                ));
            } else {
                lines.push(Line::from(
                    "Authorized explanation  Not available or authorization revoked",
                ));
            }

            lines.push(Line::from(""));
            lines.push(Line::from("References"));
            lines.push(Line::from(format!(
                "Trace  {}",
                visible_text(&self.request.trace.trace_id)
            )));
            lines.push(Line::from(format!(
                "Source  {}",
                visible_text(self.request.trace.source_id.as_str())
            )));
            lines.push(Line::from(format!("Revision  {}", row.revision)));
            if let Some(revision) = self.current_revision {
                lines.push(Line::from(format!("Current revision  {revision}")));
            }
            lines.push(Line::from(format!(
                "Snapshot  {}",
                self.request.trace.snapshot_id
            )));
            lines.push(Line::from(format!(
                "Trace evidence  {}",
                self.request.trace.execution()
            )));
            if let Some(task) = &parsed.task {
                lines.push(Line::from(format!("Task  {}", visible_text(task))));
            }
            if let Some(model) = &parsed.model {
                lines.push(Line::from(format!("Model  {}", visible_text(model))));
            }
            if let Some(detail) = &row.private_detail {
                lines.push(Line::from(format!(
                    "Receipt  {}",
                    visible_text(&detail.receipt_id)
                )));
            } else {
                lines.push(Line::from("Receipt  Not available"));
            }
            for raw in &parsed.raw_scores {
                lines.push(Line::from(format!(
                    "Raw score input  {}",
                    visible_text(raw)
                )));
            }
            for other in &parsed.other {
                lines.push(Line::from(format!(
                    "Raw evaluation detail  {}",
                    visible_text(other)
                )));
            }
        } else {
            lines.push(Line::from(format!(
                "Source  {}",
                visible_text(self.request.trace.source_id.as_str())
            )));
        }
        lines
    }

    pub(super) fn empty(&self) -> &'static str {
        match &self.request.view {
            EvaluationView::SourceSummary { after: None } => {
                "No retained evaluation outcomes in this source."
            }
            EvaluationView::Revisions { before: None } => {
                "No evaluation outcome has been recorded for this trace."
            }
            _ => "No further retained outcomes on this page.",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace() -> TraceEvaluationEntry {
        TraceEvaluationEntry {
            source_id: ExtensionId::parse("otlp.fixture").unwrap(),
            trace_id: "11".repeat(16),
            snapshot_id: 3.into(),
            observed_ok: 1,
            observed_error: 0,
            observed_unset: 0,
        }
    }

    fn detail() -> EvaluationDetailEntry {
        EvaluationDetailEntry {
            source: trace().source_id,
            trace_id: trace().trace_id,
            revision: 1,
            receipt_id: "ab".repeat(16),
            snapshot_id: 4.into(),
        }
    }

    fn page(rows: Vec<EvaluationRow>, summary: bool) -> EvaluationPage {
        EvaluationPage {
            request: EvaluationRead {
                trace: trace(),
                view: if summary {
                    EvaluationView::SourceSummary { after: None }
                } else {
                    EvaluationView::Revisions { before: None }
                },
            },
            current_revision: Some(2),
            rows,
            continuation: None,
        }
    }

    fn rendered(page: &EvaluationPage, selected: usize) -> String {
        page.details(selected)
            .into_iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn private_detail_action_uses_the_selected_revision_receipt() {
        let detail = detail();
        let page = page(
            vec![
                EvaluationRow {
                    trace_id: detail.trace_id.clone(),
                    revision: 2,
                    passed: true,
                    details: vec![],
                    private_detail: None,
                },
                EvaluationRow {
                    trace_id: detail.trace_id.clone(),
                    revision: 1,
                    passed: false,
                    details: vec![],
                    private_detail: Some(detail.clone()),
                },
            ],
            false,
        );
        assert!(!page.keys(0).contains("d private"));
        assert!(matches!(
            page.action(KeyCode::Char('d'), 0),
            WorkInput::None
        ));
        assert!(page.keys(1).starts_with("d private"));
        let WorkInput::RevealEvaluation(selected) = page.action(KeyCode::Char('d'), 1) else {
            panic!("the selected revision did not request private detail");
        };
        assert_eq!(selected.source, detail.source);
        assert_eq!(selected.trace_id, detail.trace_id);
        assert_eq!(selected.revision, detail.revision);
        assert_eq!(selected.receipt_id, detail.receipt_id);
        assert_eq!(selected.snapshot_id, detail.snapshot_id);
    }

    #[test]
    fn failed_criterion_observed_result_and_expected_threshold_are_shown_with_receipt_in_references()
     {
        let detail = detail();
        let page = page(
            vec![EvaluationRow {
                trace_id: detail.trace_id.clone(),
                revision: 3,
                passed: false,
                details: vec![
                    "Task task-1".into(),
                    "Model fixture-model".into(),
                    "fixture.criterion · failed · score 0.42".into(),
                ],
                private_detail: Some(detail.clone()),
            }],
            false,
        );
        let details = rendered(&page, 0);
        for marker in [
            "Outcome  Failed",
            "Failed criterion  fixture.criterion",
            "Observed result  0.42 · verdict failed",
            "Expected threshold  Pass · numeric threshold not recorded",
            "Authorized explanation  Available with d",
            "References",
            "Trace  11111111111111111111111111111111",
            "Source  otlp.fixture",
            "Revision  3",
            "Current revision  2",
            "Snapshot  3",
            "Task  task-1",
            "Model  fixture-model",
            "Receipt  abababababababababababababababab",
            "Raw score input  fixture.criterion · failed · score 0.42",
        ] {
            assert!(details.contains(marker), "missing {marker}\n{details}");
        }
        let label = &page.row_labels()[0];
        assert!(
            label.contains("Failed") && label.contains("fixture.criterion"),
            "{label}"
        );
        for forbidden in [
            "r3",
            "Revision",
            "Receipt",
            "Raw score",
            "task-1",
            "fixture-model",
        ] {
            assert!(
                !label.contains(forbidden),
                "{forbidden} leaked into list: {label}"
            );
        }
    }

    #[test]
    fn missing_score_is_unknown_and_zero_is_a_meaningful_observed_value() {
        let page = page(
            vec![
                EvaluationRow {
                    trace_id: trace().trace_id,
                    revision: 2,
                    passed: false,
                    details: vec!["fixture.criterion · failed · score unknown".into()],
                    private_detail: None,
                },
                EvaluationRow {
                    trace_id: "22".repeat(16),
                    revision: 2,
                    passed: false,
                    details: vec!["fixture.criterion · failed · score 0".into()],
                    private_detail: None,
                },
            ],
            true,
        );
        let unknown = rendered(&page, 0);
        assert!(unknown.contains("Observed result  Not recorded (unknown) · verdict failed"));
        assert!(!unknown.contains("Observed result  0"), "{unknown}");
        let zero = rendered(&page, 1);
        assert!(
            zero.contains("Observed result  0 · verdict failed"),
            "{zero}"
        );
        assert!(!zero.contains("Not recorded (unknown)"), "{zero}");
        let labels = page.row_labels();
        assert!(!labels.iter().any(|label| label.contains("score")));
    }

    #[test]
    fn revoked_detail_cannot_be_revealed_copied_or_leaked_from_the_list() {
        let revoked = detail();
        let page = page(
            vec![EvaluationRow {
                trace_id: revoked.trace_id.clone(),
                revision: 1,
                passed: false,
                details: vec![
                    "Task task-1".into(),
                    "fixture.criterion · failed · score unknown".into(),
                ],
                private_detail: None,
            }],
            true,
        );
        assert!(!page.keys(0).contains("d private"));
        assert!(matches!(
            page.action(KeyCode::Char('d'), 0),
            WorkInput::None
        ));
        let details = rendered(&page, 0);
        let label = &page.row_labels()[0];
        for forbidden in [
            revoked.receipt_id.as_str(),
            "Authorized explanation  Available",
            "private",
        ] {
            assert!(!details.contains(forbidden), "{forbidden}\n{details}");
            assert!(!label.contains(forbidden), "{forbidden}\n{label}");
        }
        assert!(details.contains("Authorized explanation  Not available or authorization revoked"));
        assert!(details.contains("Receipt  Not available"));
    }

    #[test]
    fn list_labels_use_current_relation_without_raw_revision_or_envelope_fields() {
        let page = page(
            vec![
                EvaluationRow {
                    trace_id: trace().trace_id,
                    revision: 2,
                    passed: true,
                    details: vec![
                        "Task task-1".into(),
                        "Model fixture-model".into(),
                        "fixture.criterion · passed · score 1.0".into(),
                    ],
                    private_detail: None,
                },
                EvaluationRow {
                    trace_id: trace().trace_id,
                    revision: 1,
                    passed: false,
                    details: vec!["fixture.criterion · failed · score 0.0".into()],
                    private_detail: None,
                },
            ],
            false,
        );
        let labels = page.row_labels();
        assert_eq!(labels[0], "Passed · fixture.criterion · Current");
        assert_eq!(labels[1], "Failed · fixture.criterion · Earlier revision");
        for label in &labels {
            for forbidden in ["r1", "r2", "Task", "Model", "score", "Receipt", "Raw score"] {
                assert!(!label.contains(forbidden), "{forbidden}: {label}");
            }
        }
    }
}
