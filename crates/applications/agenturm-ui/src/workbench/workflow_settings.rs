//! Operator-owned Workflow settings with exact displayed policy revisions.

use super::*;
use agenturm_kernel::workflow_notifications::{
    WorkflowNotificationAuthority, WorkflowNotificationPolicy, WorkflowPolicyChange,
    WorkflowThresholds,
};
use std::time::{SystemTime, UNIX_EPOCH};

const USD_NANOS: u64 = 1_000_000_000;
const MINUTE_NS: u64 = 60_000_000_000;
const INPUT_LIMIT: usize = 32;
const FIELDS: usize = 5;

pub(super) struct Settings {
    authority: WorkflowNotificationAuthority,
    policy: Box<WorkflowNotificationPolicy>,
    cursor: usize,
    thresholds: [ThresholdDraft; 3],
    saved_thresholds_pending: bool,
    notice: Option<&'static str>,
    discard_armed: bool,
    technical: bool,
}

struct ThresholdDraft {
    text: String,
    edited: bool,
}

impl Settings {
    pub(super) fn new(
        policy: Box<WorkflowNotificationPolicy>,
        authority: WorkflowNotificationAuthority,
    ) -> Self {
        Self {
            thresholds: drafts(&policy.thresholds),
            policy,
            authority,
            cursor: 0,
            saved_thresholds_pending: false,
            notice: None,
            discard_armed: false,
            technical: false,
        }
    }

    pub(super) fn apply(
        &mut self,
        policy: Box<WorkflowNotificationPolicy>,
        authority: WorkflowNotificationAuthority,
    ) {
        let same_history = authority.includes(&self.authority);
        let thresholds_saved = same_history && self.saved_thresholds_pending;
        let desktop_changed = same_history && self.policy.desktop_enabled != policy.desktop_enabled;
        let snooze_changed =
            same_history && self.policy.snoozed_until_unix_ns != policy.snoozed_until_unix_ns;
        if !same_history
            || self.saved_thresholds_pending
            || self.policy.thresholds != policy.thresholds
        {
            self.thresholds = drafts(&policy.thresholds);
        }
        self.notice = if thresholds_saved {
            Some("Thresholds saved")
        } else if desktop_changed {
            Some(match policy.desktop_enabled {
                Some(true) => "Desktop notifications saved · on",
                Some(false) => "Desktop notifications saved · off",
                None => "Desktop notifications saved · inherited",
            })
        } else if snooze_changed {
            Some(if policy.snoozed_until_unix_ns.is_some() {
                "Snooze saved"
            } else {
                "Snooze ended"
            })
        } else {
            None
        };
        self.saved_thresholds_pending = false;
        self.discard_armed = false;
        self.policy = policy;
        self.authority = authority;
    }

    /// Only the three threshold fields hold operator-authored drafts. Desktop
    /// and snooze are explicit commands with an immediate receipt.
    fn dirty(&self) -> bool {
        self.thresholds.iter().any(|draft| draft.edited)
    }

    fn save(&self, change: WorkflowPolicyChange) -> WorkInput {
        WorkInput::Command(WorkCommand::ChangeWorkflowSettings {
            authority: self.authority.clone(),
            expected_revision: self.policy.revision,
            change,
        })
    }

    pub(super) fn key(&mut self, key: event::KeyEvent) -> WorkInput {
        if key.code != KeyCode::Esc {
            self.discard_armed = false;
        }
        match key.code {
            KeyCode::Char('#') => {
                self.technical = !self.technical;
                self.notice = None;
                return WorkInput::None;
            }
            KeyCode::Esc => {
                if self.dirty() && !self.discard_armed {
                    self.discard_armed = true;
                    self.notice =
                        Some("Unsaved threshold changes · Esc again to discard · Ctrl+S save");
                    return WorkInput::None;
                }
                self.discard_armed = false;
                return WorkInput::Back;
            }
            KeyCode::Down | KeyCode::Tab => self.cursor = (self.cursor + 1) % FIELDS,
            KeyCode::Up | KeyCode::BackTab => self.cursor = (self.cursor + FIELDS - 1) % FIELDS,
            KeyCode::Enter | KeyCode::Char(' ') if self.cursor == 0 => {
                self.saved_thresholds_pending = false;
                self.notice = None;
                return self.save(WorkflowPolicyChange::SetDesktop(
                    !self.policy.desktop_enabled.unwrap_or(false),
                ));
            }
            KeyCode::Char('z') | KeyCode::Enter
                if self.cursor == 4 || key.code == KeyCode::Char('z') =>
            {
                self.saved_thresholds_pending = false;
                self.notice = None;
                return self.save(WorkflowPolicyChange::ToggleSnooze);
            }
            KeyCode::Char('s') if key.modifiers == KeyModifiers::CONTROL => {
                if let Some(thresholds) = self.parsed_thresholds() {
                    self.saved_thresholds_pending = true;
                    self.notice = None;
                    return self.save(WorkflowPolicyChange::SetThresholds(thresholds));
                }
                self.notice = Some(
                    "Threshold not saved · enter a nonnegative number with supported precision",
                );
                return WorkInput::None;
            }
            _ if (1..=3).contains(&self.cursor) => {
                let draft = &mut self.thresholds[self.cursor - 1];
                match key.code {
                    KeyCode::Backspace => {
                        draft.text.pop();
                        draft.edited = true;
                    }
                    KeyCode::Delete => {
                        draft.text.clear();
                        draft.edited = true;
                    }
                    KeyCode::Char(ch)
                        if (ch.is_ascii_digit() || ch == '.') && draft.text.len() < INPUT_LIMIT =>
                    {
                        draft.text.push(ch);
                        draft.edited = true;
                    }
                    _ => return WorkInput::None,
                }
            }
            _ => return WorkInput::None,
        }
        self.notice = None;
        WorkInput::None
    }

    fn parsed_thresholds(&self) -> Option<WorkflowThresholds> {
        let parse = |index: usize, scale, stored| {
            let draft = &self.thresholds[index];
            if draft.edited {
                scaled_decimal(&draft.text, scale)
            } else {
                Some(stored)
            }
        };
        let current = &self.policy.thresholds;
        let thresholds = WorkflowThresholds {
            tokens: parse(0, 1, current.tokens)?,
            usd_nanos: parse(1, USD_NANOS, current.usd_nanos)?,
            duration_ns: parse(2, MINUTE_NS, current.duration_ns)?,
        };
        thresholds.is_valid().then_some(thresholds)
    }

    pub(super) fn draw(&self, frame: &mut Frame, pending: bool, status: Option<&str>) {
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(3),
        ])
        .areas(frame.area());
        frame.render_widget(
            Paragraph::new(" Agenturm / Workflow settings").style(heading_style()),
            header,
        );
        let desktop = match self.policy.desktop_enabled {
            Some(false) => "Off (disabled)",
            Some(true) => "On (explicit)",
            None => "Inherited · watch config",
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok());
        let snooze = match (self.policy.snoozed_until_unix_ns, now) {
            (Some(until), Some(now)) if until > now => format!(
                "Until {} UTC · {}m left",
                utc_hhmm(until),
                (until - now).div_ceil(MINUTE_NS)
            ),
            (Some(until), _) => format!("Ended {} UTC · z snoozes 10m", utc_hhmm(until)),
            (None, _) => "Off · z snoozes 10m".into(),
        };
        let duration = &self.thresholds[2];
        let elapsed = if !duration.edited
            && scaled_decimal(&duration.text, MINUTE_NS) != Some(self.policy.thresholds.duration_ns)
        {
            format!("≈{}", duration.text)
        } else {
            duration.text.clone()
        };
        let fields = [
            ("Desktop alerts", desktop.to_owned()),
            ("Task tokens (0 off)", self.thresholds[0].text.clone()),
            ("Task cost USD (0 off)", self.thresholds[1].text.clone()),
            ("Task minutes (0 off)", elapsed),
            ("Snooze", snooze),
        ];
        let mut lines = fields
            .into_iter()
            .enumerate()
            .map(|(index, (label, value))| {
                let selected = index == self.cursor;
                let text_field = (1..=3).contains(&index);
                let label = format!("{} {label:<21}", if selected { "›" } else { " " });
                let line = crate::components::field(
                    &label,
                    &value,
                    "",
                    selected && text_field,
                    body.width.saturating_sub(2),
                );
                if selected && !text_field {
                    line.style(selection_style())
                } else {
                    line
                }
            })
            .collect::<Vec<_>>();
        if self.dirty() {
            lines.push(Line::styled(
                " unsaved changes · Ctrl+S save or Esc discard",
                label_style(),
            ));
        }
        if self.technical {
            lines.push(Line::from(format!(
                " Policy origin · revision {} · snapshot {} · applies to the current live policy only",
                self.policy.revision, self.authority.snapshot_id
            )));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .wrap(Wrap { trim: false })
                .block(panel(" Workflow notification policy ")),
            body,
        );
        frame.render_widget(
            Paragraph::new(vec![
                crate::components::legend(
                    if self.dirty() {
                        "Tab fields · Enter change · Ctrl+S save · Esc discard"
                    } else {
                        "Tab fields · Enter change · Ctrl+S save thresholds"
                    },
                    footer,
                ),
                crate::components::legend(
                    "Del clear (not zero) · z snooze · # details · Esc back",
                    footer,
                ),
                Line::from(self.notice.or(status).map(visible_text).unwrap_or_else(|| {
                    if pending {
                        "Reading Workflow policy…".into()
                    } else {
                        String::new()
                    }
                })),
            ])
            .style(theme::footer()),
            footer,
        );
    }
}

fn utc_hhmm(unix_ns: u64) -> String {
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(unix_ns)).map_or_else(
        |_| "unknown".into(),
        |time| format!("{:02}:{:02}", time.hour(), time.minute()),
    )
}

fn drafts(values: &WorkflowThresholds) -> [ThresholdDraft; 3] {
    [
        values.tokens.to_string(),
        format_decimal(values.usd_nanos, USD_NANOS),
        format_decimal(values.duration_ns, MINUTE_NS),
    ]
    .map(|text| ThresholdDraft {
        text,
        edited: false,
    })
}

fn scaled_decimal(input: &str, scale: u64) -> Option<u64> {
    let input = input.trim();
    let (whole, fraction) = input.split_once('.').unwrap_or((input, ""));
    if input.is_empty()
        || (whole.is_empty() && fraction.is_empty())
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let scale = u128::from(scale);
    let whole = if whole.is_empty() {
        0
    } else {
        whole.parse::<u128>().ok()?
    };
    let fraction = fraction.trim_end_matches('0');
    let offset = if fraction.is_empty() {
        0
    } else {
        let divisor = 10_u128.checked_pow(u32::try_from(fraction.len()).ok()?)?;
        let scaled = fraction.parse::<u128>().ok()?.checked_mul(scale)?;
        if scaled % divisor != 0 {
            return None;
        }
        scaled / divisor
    };
    u64::try_from(whole.checked_mul(scale)?.checked_add(offset)?).ok()
}

pub(super) fn format_decimal(value: u64, scale: u64) -> String {
    let mut remainder = value % scale;
    let mut text = (value / scale).to_string();
    if remainder != 0 {
        text.push('.');
        // This is exact for USD and for any decimal minutes entered here.
        // Externally supplied values with repeating decimal minutes remain
        // exact unless the operator explicitly edits this field.
        for _ in 0..11 {
            remainder *= 10;
            let digit = u8::try_from(remainder / scale).expect("decimal digit");
            text.push(char::from(b'0' + digit));
            remainder %= scale;
            if remainder == 0 {
                break;
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{Terminal, backend::TestBackend};

    #[test]
    fn dirty_threshold_drafts_require_a_second_escape_and_survive_help_and_apply() {
        let authority = WorkflowNotificationAuthority {
            history_identity: "visible-history".into(),
            snapshot_id: 30.into(),
        };
        let base = WorkflowNotificationPolicy {
            revision: 4,
            thresholds: WorkflowThresholds {
                tokens: 10,
                duration_ns: 1,
                ..Default::default()
            },
            ..Default::default()
        };
        let key = |code| event::KeyEvent::new(code, KeyModifiers::NONE);
        let mut settings = Settings::new(Box::new(base), authority.clone());
        assert!(matches!(settings.key(key(KeyCode::Esc)), WorkInput::Back));

        let mut settings = Settings::new(Box::new(base), authority.clone());
        settings.key(key(KeyCode::Tab));
        settings.key(key(KeyCode::Delete));
        settings.key(key(KeyCode::Char('4')));
        settings.key(key(KeyCode::Char('2')));
        let mut terminal = Terminal::new(TestBackend::new(60, 18)).unwrap();
        terminal
            .draw(|frame| settings.draw(frame, false, None))
            .unwrap();
        let screen = terminal.backend().to_string();
        assert!(screen.contains("Esc discard"));
        // A desktop-only policy refresh keeps the unsaved draft.
        settings.apply(
            Box::new(WorkflowNotificationPolicy {
                desktop_enabled: Some(true),
                revision: 5,
                ..base
            }),
            authority.clone(),
        );
        assert!(settings.dirty());
        assert!(matches!(settings.key(key(KeyCode::Esc)), WorkInput::None));
        terminal
            .draw(|frame| settings.draw(frame, false, None))
            .unwrap();
        assert!(
            terminal
                .backend()
                .to_string()
                .contains("Esc again to discard")
        );
        assert!(settings.dirty());
        // Typing cancels the armed discard, so a later single Escape cannot
        // silently throw away the draft.
        settings.key(key(KeyCode::Char('0')));
        assert!(matches!(settings.key(key(KeyCode::Esc)), WorkInput::None));
        assert!(settings.dirty());
        assert!(matches!(settings.key(key(KeyCode::Esc)), WorkInput::Back));
    }

    #[test]
    fn threshold_input_preserves_exact_units_and_rejects_invalid_or_overflow() {
        assert_eq!(scaled_decimal("0", USD_NANOS), Some(0));
        assert_eq!(scaled_decimal("12.1200", USD_NANOS), Some(12_120_000_000));
        assert_eq!(scaled_decimal(".000000001", USD_NANOS), Some(1));
        assert_eq!(scaled_decimal("0.00000000005", MINUTE_NS), Some(3));
        assert_eq!(scaled_decimal("2.5", MINUTE_NS), Some(150_000_000_000));
        assert_eq!(scaled_decimal("18446744073709551615", 1), Some(u64::MAX));
        for input in ["", ".", "-1", "NaN", "inf", "1.2.3"] {
            assert_eq!(scaled_decimal(input, USD_NANOS), None);
        }
        assert_eq!(scaled_decimal("18446744073709551616", 1), None);
        assert_eq!(scaled_decimal("1.5", 1), None);
        assert_eq!(scaled_decimal("0.00000000001", MINUTE_NS), None);
        assert_eq!(format_decimal(12_120_000_000, USD_NANOS), "12.12");
        assert_eq!(format_decimal(3, MINUTE_NS), "0.00000000005");
    }

    #[test]
    fn settings_keep_exact_authority_and_preserve_untouched_precision_at_each_width() {
        let authority = WorkflowNotificationAuthority {
            history_identity: "visible-history".into(),
            snapshot_id: 30.into(),
        };
        let base = WorkflowNotificationPolicy {
            revision: 4,
            thresholds: WorkflowThresholds {
                duration_ns: 1,
                ..Default::default()
            },
            ..Default::default()
        };
        for (width, height) in [(120, 32), (80, 24), (60, 18)] {
            let mut settings = Settings::new(Box::new(base), authority.clone());
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal
                .draw(|frame| settings.draw(frame, false, None))
                .unwrap();
            let screen = terminal.backend().to_string();
            for marker in [
                "Workflow settings",
                "Desktop alerts",
                "Inherited · watch config",
                "Task tokens (0 off)",
                "Task cost USD (0 off)",
                "Task minutes (0 off)",
                "Snooze",
                "Off · z snoozes 10m",
                "Ctrl+S save thresholds",
                "Workflow notification policy",
            ] {
                assert!(screen.contains(marker), "{width}×{height} missing {marker}");
            }
            assert!(!screen.contains("revision 4"), "{screen}");
            assert!(!screen.contains("snapshot 30"), "{screen}");
            assert!(!screen.contains("0 disables a threshold"));
            let key = |code| event::KeyEvent::new(code, KeyModifiers::NONE);
            assert!(matches!(settings.key(key(KeyCode::Enter)),
                WorkInput::Command(WorkCommand::ChangeWorkflowSettings {
                    authority: held, expected_revision: 4, change: WorkflowPolicyChange::SetDesktop(true),
                }) if held == authority));
            settings.apply(
                Box::new(WorkflowNotificationPolicy {
                    desktop_enabled: Some(true),
                    revision: 5,
                    ..base
                }),
                authority.clone(),
            );
            settings.key(key(KeyCode::Tab));
            settings.key(key(KeyCode::Delete));
            let save = event::KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
            assert!(matches!(settings.key(save), WorkInput::None));
            assert_eq!(
                settings.notice,
                Some("Threshold not saved · enter a nonnegative number with supported precision")
            );
            assert_eq!(
                settings.thresholds[0].text, "",
                "clearing a field stays empty for editing instead of becoming zero"
            );
            settings.key(key(KeyCode::Char('4')));
            settings.key(key(KeyCode::Char('2')));
            assert!(matches!(settings.key(save),
                WorkInput::Command(WorkCommand::ChangeWorkflowSettings {
                    authority: held, expected_revision: 5,
                    change: WorkflowPolicyChange::SetThresholds(WorkflowThresholds {
                        tokens: 42, usd_nanos: 0, duration_ns: 1,
                    }),
                }) if held == authority));
            assert!(matches!(settings.key(key(KeyCode::Char('z'))),
                WorkInput::Command(WorkCommand::ChangeWorkflowSettings {
                    authority: held, expected_revision: 5, change: WorkflowPolicyChange::ToggleSnooze,
                }) if held == authority));
            assert!(matches!(settings.key(key(KeyCode::Esc)), WorkInput::None));
            assert!(matches!(settings.key(key(KeyCode::Esc)), WorkInput::Back));
        }
    }

    #[test]
    fn settings_report_save_results_and_show_snooze_expiry_without_persisting_cancel() {
        let authority = WorkflowNotificationAuthority {
            history_identity: "visible-history".into(),
            snapshot_id: 30.into(),
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos() as u64;
        let snoozed = now + 9 * MINUTE_NS;
        let base = WorkflowNotificationPolicy {
            revision: 4,
            desktop_enabled: Some(false),
            snoozed_until_unix_ns: Some(snoozed),
            thresholds: WorkflowThresholds {
                tokens: 10,
                usd_nanos: 2_500_000_000,
                duration_ns: 5 * MINUTE_NS,
            },
            ..Default::default()
        };
        let key = |code| event::KeyEvent::new(code, KeyModifiers::NONE);
        let mut settings = Settings::new(Box::new(base), authority.clone());
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| settings.draw(frame, false, None))
            .unwrap();
        let screen = terminal.backend().to_string();
        assert!(screen.contains("Off (disabled)"), "{screen}");
        assert!(screen.contains("Until"), "{screen}");
        assert!(screen.contains("UTC"), "{screen}");
        assert!(screen.contains("m left"), "{screen}");
        assert!(screen.contains("Task tokens (0 off)"), "{screen}");
        assert!(screen.contains("Task cost USD (0 off)"), "{screen}");
        assert!(screen.contains("Task minutes (0 off)"), "{screen}");

        // Desktop toggle is an explicit command, and its result is confirmed.
        assert!(matches!(
            settings.key(key(KeyCode::Enter)),
            WorkInput::Command(WorkCommand::ChangeWorkflowSettings {
                change: WorkflowPolicyChange::SetDesktop(true),
                ..
            })
        ));
        settings.apply(
            Box::new(WorkflowNotificationPolicy {
                desktop_enabled: Some(true),
                revision: 5,
                ..base
            }),
            authority.clone(),
        );
        assert_eq!(
            settings.notice,
            Some("Desktop notifications saved · on"),
            "a successful policy change reports its saved state"
        );
        terminal
            .draw(|frame| settings.draw(frame, false, None))
            .unwrap();
        let screen = terminal.backend().to_string();
        assert!(
            screen.contains("Desktop notifications saved · on"),
            "{screen}"
        );
        assert!(screen.contains("On (explicit)"), "{screen}");

        // End snooze reports its own result and expiry disappears.
        assert!(matches!(
            settings.key(key(KeyCode::Char('z'))),
            WorkInput::Command(WorkCommand::ChangeWorkflowSettings {
                change: WorkflowPolicyChange::ToggleSnooze,
                ..
            })
        ));
        settings.apply(
            Box::new(WorkflowNotificationPolicy {
                snoozed_until_unix_ns: None,
                revision: 6,
                desktop_enabled: Some(true),
                thresholds: base.thresholds,
            }),
            authority.clone(),
        );
        assert_eq!(settings.notice, Some("Snooze ended"));
        terminal
            .draw(|frame| settings.draw(frame, false, None))
            .unwrap();
        let screen = terminal.backend().to_string();
        assert!(screen.contains("Off · z snoozes 10m"), "{screen}");

        // Cancel after dirty threshold edits emits no write and discards.
        settings.key(key(KeyCode::Tab));
        settings.key(key(KeyCode::Char('9')));
        assert!(settings.dirty());
        assert!(matches!(settings.key(key(KeyCode::Esc)), WorkInput::None));
        assert!(matches!(settings.key(key(KeyCode::Esc)), WorkInput::Back));

        // A threshold save reports "Thresholds saved" when applied.
        let mut saved = Settings::new(Box::new(base), authority.clone());
        let save = event::KeyEvent::new(KeyCode::Char('s'), KeyModifiers::CONTROL);
        saved.key(key(KeyCode::Tab));
        saved.key(key(KeyCode::Char('7')));
        assert!(matches!(saved.key(save), WorkInput::Command(_)));
        saved.apply(
            Box::new(WorkflowNotificationPolicy {
                thresholds: WorkflowThresholds {
                    tokens: 7,
                    ..base.thresholds
                },
                revision: 5,
                ..base
            }),
            authority,
        );
        assert_eq!(saved.notice, Some("Thresholds saved"));
        assert!(!saved.dirty());
    }

    #[test]
    fn settings_policy_origin_stays_off_default_and_toggles_with_hash() {
        let authority = WorkflowNotificationAuthority {
            history_identity: "visible-history".into(),
            snapshot_id: 7.into(),
        };
        let base = WorkflowNotificationPolicy {
            revision: 0,
            ..Default::default()
        };
        let key = |code| event::KeyEvent::new(code, KeyModifiers::NONE);
        let mut settings = Settings::new(Box::new(base), authority);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| settings.draw(frame, false, None))
            .unwrap();
        let screen = terminal.backend().to_string();
        assert!(screen.contains("Workflow notification policy"), "{screen}");
        assert!(!screen.contains("revision 0"), "{screen}");
        assert!(!screen.contains("snapshot 7"), "{screen}");
        assert!(!screen.contains("Policy origin"), "{screen}");
        assert!(screen.contains("# details"), "{screen}");

        assert!(matches!(
            settings.key(key(KeyCode::Char('#'))),
            WorkInput::None
        ));
        terminal
            .draw(|frame| settings.draw(frame, false, None))
            .unwrap();
        let screen = terminal.backend().to_string();
        assert!(screen.contains("Policy origin"), "{screen}");
        assert!(screen.contains("revision 0"), "{screen}");
        assert!(screen.contains("snapshot 7"), "{screen}");

        assert!(matches!(
            settings.key(key(KeyCode::Char('#'))),
            WorkInput::None
        ));
        terminal
            .draw(|frame| settings.draw(frame, false, None))
            .unwrap();
        assert!(
            !terminal.backend().to_string().contains("Policy origin"),
            "technical origin hides again"
        );
    }
}
