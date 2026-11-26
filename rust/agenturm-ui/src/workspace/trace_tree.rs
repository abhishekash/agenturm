//! Keyboard-driven navigation over structural trace span relationships.

use crate::{TraceSpanIdentity, TraceSpanNode, theme};
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Text};
use ratatui::widgets::{List, ListItem, ListState, Paragraph, Wrap};
use std::collections::BTreeSet;

#[derive(Clone, Debug)]
pub(super) struct Navigator {
    nodes: Vec<TraceSpanNode>,
    parents: Vec<Option<usize>>,
    children: Vec<Vec<usize>>,
    collapsed: BTreeSet<TraceSpanIdentity>,
    selected: Option<TraceSpanIdentity>,
}

pub(super) enum Input {
    Handled,
    Close,
    Quit,
    OpenOperation(TraceSpanIdentity, crate::TraceOperationTarget),
    NoOperation(TraceSpanIdentity),
}

impl Navigator {
    pub(super) fn new(nodes: Vec<TraceSpanNode>) -> Option<Self> {
        if nodes.is_empty() {
            return None;
        }
        let mut first_by_span = std::collections::HashMap::new();
        for (index, node) in nodes.iter().enumerate() {
            first_by_span
                .entry(node.identity.span_id.as_str())
                .or_insert(index);
        }
        let parents = nodes
            .iter()
            .map(|node| {
                node.parent_span_id
                    .as_deref()
                    .and_then(|parent| first_by_span.get(parent).copied())
                    .filter(|parent| *parent != first_by_span[&node.identity.span_id.as_str()])
            })
            .collect::<Vec<_>>();
        let mut children = vec![Vec::new(); nodes.len()];
        for (index, parent) in parents.iter().enumerate() {
            if let Some(parent) = parent {
                children[*parent].push(index);
            }
        }
        let selected = nodes.first().map(|node| node.identity.clone());
        Some(Self {
            nodes,
            parents,
            children,
            collapsed: BTreeSet::new(),
            selected,
        })
    }

    pub(super) fn select_identity(&mut self, identity: &TraceSpanIdentity) {
        if self.nodes.iter().any(|node| &node.identity == identity) {
            self.selected = Some(identity.clone());
        }
    }

    pub(super) fn selected_identity(&self) -> Option<&TraceSpanIdentity> {
        self.selected.as_ref()
    }

    pub(super) fn key(&mut self, key: KeyCode) -> Input {
        if key == KeyCode::Esc {
            return Input::Close;
        }
        if key == KeyCode::Char('q') {
            return Input::Quit;
        }
        let Some(index) = self.selected_index() else {
            return Input::Handled;
        };
        match key {
            KeyCode::Up | KeyCode::Char('k') => self.move_visible(index, false),
            KeyCode::Down | KeyCode::Char('j') => self.move_visible(index, true),
            KeyCode::Left => {
                let identity = self.nodes[index].identity.clone();
                if self.collapsed.remove(&identity) {
                    return Input::Handled;
                }
                if let Some(parent) = self.parents[index] {
                    self.selected = Some(self.nodes[parent].identity.clone());
                }
            }
            KeyCode::Right => {
                let identity = self.nodes[index].identity.clone();
                if self.children[index].is_empty() {
                    return Input::Handled;
                }
                if self.collapsed.remove(&identity) {
                    return Input::Handled;
                }
                let first_child = self.children[index][0];
                self.selected = Some(self.nodes[first_child].identity.clone());
            }
            KeyCode::Enter => {
                let node = &self.nodes[index];
                return node.target.clone().map_or_else(
                    || Input::NoOperation(node.identity.clone()),
                    |target| Input::OpenOperation(node.identity.clone(), target),
                );
            }
            _ => return Input::Handled,
        }
        Input::Handled
    }

    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, message: Option<&str>) {
        let [header, body, footer] = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(1),
            Constraint::Length(2),
        ])
        .areas(area);
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(format!(" Agenturm / Trace {}", self.trace_id()))
                    .style(crate::heading_style()),
                Line::from(format!(
                    " {} spans · selected by exact trace/span identity",
                    self.nodes.len()
                ))
                .style(theme::muted()),
            ]),
            header,
        );
        let [list, detail] = if body.width >= 88 {
            Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)]).areas(body)
        } else {
            Layout::vertical([
                Constraint::Min(3),
                Constraint::Length((body.height / 2).max(3)),
            ])
            .areas(body)
        };
        let visible = self.visible();
        let items = visible
            .iter()
            .map(|(index, depth)| {
                let node = &self.nodes[*index];
                let glyph = if self.parents[*index].is_none() && node.parent_span_id.is_some() {
                    "!"
                } else if self.children[*index].is_empty() {
                    "·"
                } else if self.collapsed.contains(&node.identity) {
                    "▸"
                } else {
                    "▾"
                };
                ListItem::new(format!(
                    "{}{} {} · {} · {}",
                    "  ".repeat(*depth),
                    glyph,
                    node.label,
                    node.status,
                    node.duration
                ))
            })
            .collect::<Vec<_>>();
        let selected = visible.iter().position(|(index, _)| {
            self.selected
                .as_ref()
                .is_some_and(|identity| &self.nodes[*index].identity == identity)
        });
        let mut state = ListState::default().with_selected(selected);
        frame.render_stateful_widget(
            List::new(items)
                .block(crate::panel("Execution tree"))
                .highlight_symbol("› ")
                .highlight_style(crate::selection_style()),
            list,
            &mut state,
        );
        let node = self.selected_index().map(|index| &self.nodes[index]);
        let mut lines = Vec::new();
        if let Some(node) = node {
            lines.extend([
                Line::from(format!("Span {}", node.identity.span_id)),
                Line::from(format!("Status {}", node.status)),
                Line::from(format!("Duration {}", node.duration)),
                Line::from(format!(
                    "Parent {}",
                    node.parent_span_id.as_deref().unwrap_or("none recorded")
                )),
                Line::from(format!("Source {}", node.identity.source_id)),
                Line::from(format!(
                    "Event {} r{}",
                    node.identity.event_id, node.identity.revision
                )),
                Line::from(match &node.target {
                    Some(target) => {
                        format!("Linked operation {} · Enter to open", target.operation_id)
                    }
                    None => "No exact linked operation recorded".into(),
                }),
            ]);
        }
        if let Some(message) = message {
            lines.push(Line::from(message).style(theme::muted()));
        }
        frame.render_widget(
            Paragraph::new(Text::from(lines))
                .block(crate::panel("Selected span"))
                .wrap(Wrap { trim: true }),
            detail,
        );
        let detached = (0..self.nodes.len()).any(|index| {
            self.parents[index].is_none() && self.nodes[index].parent_span_id.is_some()
        });
        frame.render_widget(
            Paragraph::new(if area.width < 80 {
                if detached {
                    "↑↓ select ←/→ tree Enter op Esc back ! off-page parent"
                } else {
                    "↑↓ select ←/→ tree Enter op Esc back"
                }
            } else if detached {
                "↑↓ select · ← parent/collapse · → expand/child · Enter linked operation · Esc back · ! parent outside loaded page"
            } else if area.width < 110 {
                "↑↓ select · ← parent · → child/expand · Enter linked operation · Esc back"
            } else {
                "↑↓ select · ← parent/collapse · → expand/child · Enter linked operation · Esc back"
            })
            .style(theme::muted()),
            footer,
        );
    }

    fn trace_id(&self) -> &str {
        self.nodes
            .first()
            .map_or("unknown", |node| node.identity.trace_id.as_str())
    }

    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.nodes
            .iter()
            .position(|node| &node.identity == selected)
    }

    fn visible(&self) -> Vec<(usize, usize)> {
        let roots = (0..self.nodes.len())
            .filter(|index| self.parents[*index].is_none())
            .collect::<Vec<_>>();
        let mut output = Vec::with_capacity(self.nodes.len());
        let mut seen = BTreeSet::new();
        let mut stack = roots
            .iter()
            .rev()
            .map(|index| (*index, 0usize))
            .collect::<Vec<_>>();
        while let Some((index, depth)) = stack.pop() {
            if !seen.insert(index) {
                continue;
            }
            output.push((index, depth));
            if !self.collapsed.contains(&self.nodes[index].identity) {
                stack.extend(
                    self.children[index]
                        .iter()
                        .rev()
                        .map(|child| (*child, depth + 1)),
                );
            }
        }
        for index in 0..self.nodes.len() {
            if seen.contains(&index) {
                continue;
            }
            // Cycles or spans detached by bounded pages remain visible.
            seen.insert(index);
            output.push((index, 0));
            if !self.collapsed.contains(&self.nodes[index].identity) {
                stack.extend(self.children[index].iter().rev().map(|child| (*child, 1)));
            }
            while let Some((child, depth)) = stack.pop() {
                if seen.insert(child) {
                    output.push((child, depth));
                    if !self.collapsed.contains(&self.nodes[child].identity) {
                        stack.extend(
                            self.children[child]
                                .iter()
                                .rev()
                                .map(|next| (*next, depth + 1)),
                        );
                    }
                }
            }
        }
        output
    }

    fn move_visible(&mut self, index: usize, down: bool) {
        let visible = self.visible();
        let Some(position) = visible.iter().position(|(row, _)| *row == index) else {
            return;
        };
        let next = if down {
            (position + 1).min(visible.len().saturating_sub(1))
        } else {
            position.saturating_sub(1)
        };
        self.selected = Some(self.nodes[visible[next].0].identity.clone());
    }
}
