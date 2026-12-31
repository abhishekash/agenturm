//! Paint-only primitives shared by the cockpit. Data, focus and bindings belong to the views.
use crate::{surface, theme};

mod header;
#[allow(dead_code)] // Shared state vocabulary for current and upcoming views.
pub(crate) mod state;
pub(crate) use header::{RecordHeader, record_header_lines};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph},
};

/// Embedded content has a title rule, not a perimeter. Keep the old content
/// inset so a style change cannot invalidate a reader's wrap or scroll budget.
pub(crate) fn pane<'a>(title: impl Into<Line<'a>>) -> Block<'a> {
    let mut title = title.into();
    if title.width() > 0 {
        if !title
            .spans
            .first()
            .is_some_and(|s| s.content.starts_with(' '))
        {
            title.spans.insert(0, Span::raw(" "));
        }
        if !title.spans.last().is_some_and(|s| s.content.ends_with(' ')) {
            title.spans.push(Span::raw(" "));
        }
    }
    Block::default()
        .borders(Borders::TOP)
        .padding(Padding::new(1, 1, 0, 1))
        .title(title)
        .title_style(theme::foreground(theme::palette().text).add_modifier(Modifier::BOLD))
        .border_style(theme::foreground(theme::palette().border_subtle))
        .style(surface(theme::palette().surface))
}

/// Only an overlay closes its contour. The border owns the focus accent.
pub(crate) fn dialog<'a>(title: impl Into<Line<'a>>, width: u16) -> Block<'a> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .padding(Padding::horizontal(u16::from(width >= 28)))
        .title(title)
        .title_style(theme::foreground(theme::palette().text).add_modifier(Modifier::BOLD))
        .border_style(theme::foreground(theme::palette().primary))
        .style(surface(theme::palette().surface))
}

/// Keep context visible behind a chooser, without a second bright selection
/// or key strip. Touch only the exposed cells, not the area about to be painted.
pub(crate) fn open_overlay(frame: &mut Frame, parent: Rect, popup: Rect) {
    let style = if crate::colors() {
        surface(theme::palette().canvas).fg(theme::palette().muted)
    } else {
        Style::default().add_modifier(Modifier::DIM)
    }
    .remove_modifier(Modifier::BOLD | Modifier::UNDERLINED | Modifier::REVERSED);
    for band in [
        Rect::new(parent.x, parent.y, parent.width, popup.y - parent.y),
        Rect::new(
            parent.x,
            popup.bottom(),
            parent.width,
            parent.bottom() - popup.bottom(),
        ),
        Rect::new(parent.x, popup.y, popup.x - parent.x, popup.height),
        Rect::new(
            popup.right(),
            popup.y,
            parent.right() - popup.right(),
            popup.height,
        ),
    ] {
        frame.buffer_mut().set_style(band, style);
    }
    frame.render_widget(Clear, popup);
}

pub(crate) fn seam(frame: &mut Frame, column: Rect) {
    frame.render_widget(
        Block::default()
            .borders(Borders::LEFT)
            .border_style(theme::foreground(theme::palette().border_subtle)),
        column,
    );
}

pub(crate) fn columns(frame: &mut Frame, area: Rect, left: Constraint) -> [Rect; 2] {
    let [left, divider, right] =
        Layout::horizontal([left, Constraint::Length(1), Constraint::Fill(1)]).areas(area);
    seam(frame, divider);
    [left, right]
}

pub(crate) fn tab<'a>(label: impl Into<std::borrow::Cow<'a, str>>, active: bool) -> Span<'a> {
    static TEXT_MARKER: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| std::env::var_os("TERM").is_some_and(|name| name == "dumb"));
    let label = label.into();
    let label = if active && *TEXT_MARKER {
        format!(">{label}").into()
    } else {
        label
    };
    Span::styled(label, tab_style(active))
}

fn tab_style(active: bool) -> Style {
    if active {
        theme::foreground(theme::palette().primary)
            .add_modifier(Modifier::BOLD | Modifier::UNDERLINED)
    } else {
        theme::muted()
    }
}

/// In a multi-line row keep the subject bold and the metadata ordinary,
/// including when the terminal reverses the whole selection in monochrome.
pub(crate) fn rich_selection() -> Style {
    if crate::colors() {
        surface(theme::palette().cursor).fg(theme::palette().on_cursor)
    } else {
        Style::default().add_modifier(Modifier::REVERSED)
    }
}

pub(crate) fn key() -> Style {
    theme::foreground(theme::palette().primary).add_modifier(Modifier::BOLD)
}

/// Keep the primary action and Back before optional pairs, and never split a
/// key from its label. Hit rectangles come from the very same spans the
/// terminal receives.
pub(crate) fn hints<'a>(
    area: Rect,
    pairs: &[(&'a str, &'a str)],
    mut placed: impl FnMut(usize, Rect),
) -> Line<'a> {
    let mut spans = Vec::with_capacity(pairs.len() * 3);
    if pairs.is_empty() || area.is_empty() {
        return Line::from(spans);
    }
    let back = pairs.iter().position(|(k, _)| k.contains("Esc"));
    let primary = if back == Some(0) {
        (pairs.len() > 1).then_some(1).unwrap_or(0)
    } else {
        0
    };
    let mut order = Vec::with_capacity(pairs.len());
    order.push(primary);
    if let Some(back) = back
        && back != primary
    {
        order.push(back);
    }
    for index in 0..pairs.len() {
        if index != primary && Some(index) != back {
            order.push(index);
        }
    }
    let back_width = back
        .map(|i| {
            let (k, v) = pairs[i];
            Span::raw(k).width() + usize::from(!v.is_empty()) + Span::raw(v).width()
        })
        .unwrap_or(0);
    let mut back_placed = false;
    let mut x = area.x;
    for index in order {
        let (k, v) = pairs[index];
        let n = Span::raw(k).width() + usize::from(!v.is_empty()) + Span::raw(v).width();
        let gap = if x == area.x { 0 } else { 2 };
        let remaining = usize::from(area.right().saturating_sub(x));
        if gap + n > remaining {
            continue;
        }
        // A visible way out beats a second priority pair: keep room for Back.
        if Some(index) != back
            && !back_placed
            && back_width > 0
            && gap + n + 2 + back_width > remaining
        {
            continue;
        }
        if gap != 0 {
            spans.push(Span::raw("  "));
            x += 2;
        }
        spans.push(Span::styled(k, key()));
        if !v.is_empty() {
            spans.extend([
                Span::raw(" "),
                Span::styled(v, theme::foreground(theme::palette().text)),
            ]);
        }
        placed(index, Rect::new(x, area.y, n as u16, 1));
        x += n as u16;
        if Some(index) == back {
            back_placed = true;
        }
    }
    Line::from(spans)
}

/// Adapt the control-only legends owned by older screens. Never interpret
/// user text or evidence as commands. Existing contexts own their verbs.
pub(crate) fn legend(text: &str, area: Rect) -> Line<'_> {
    let pairs: Vec<_> = text
        .split(" · ")
        .flat_map(|part| part.split("   "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|group| group.split_once(' ').unwrap_or((group, "")))
        .collect();
    hints(area, &pairs, |_, _| {})
}

/// The caller owns disclosure: pass only text authorized for this surface,
/// or a fixed redaction. Do not clip unredacted text and then try to hide it.
pub(crate) fn field(
    label: &str,
    value: &str,
    placeholder: &str,
    editing: bool,
    width: u16,
) -> Line<'static> {
    let prefix = theme::clip_cells(&format!(" {label}  "), usize::from(width));
    let remaining = usize::from(width).saturating_sub(Span::raw(&prefix).width());
    let caret = usize::from(editing && remaining > 0);
    let mut spans = vec![Span::styled(prefix, theme::muted())];
    if value.is_empty() {
        if caret != 0 {
            spans.push(Span::styled("▏", key()));
        }
        spans.push(Span::styled(
            theme::clip_cells(placeholder, remaining - caret),
            theme::muted(),
        ));
    } else {
        spans.push(Span::raw(theme::tail_cells(value, remaining - caret)));
        if caret != 0 {
            spans.push(Span::styled("▏", key()));
        }
    }
    Line::from(spans).style(surface(theme::palette().panel))
}

pub(crate) fn draw_field(
    frame: &mut Frame,
    area: Rect,
    label: &str,
    value: &str,
    placeholder: &str,
    editing: bool,
) {
    frame.render_widget(
        Paragraph::new(field(label, value, placeholder, editing, area.width))
            .style(surface(theme::palette().panel)),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_whole_hints_get_a_pointer_target_and_the_exit_survives() {
        let pairs = [("Enter", "inspect"), ("修", "复"), ("Esc", "back")];
        for width in 0..35 {
            let area = Rect::new(7, 3, width, 1);
            let mut hits = vec![];
            let line = hints(area, &pairs, |index, r| hits.push((index, r)));
            assert!(line.width() <= usize::from(width));
            if width >= 8 {
                assert!(hits.iter().any(|(i, _)| *i == 2));
            }
            if width >= 24 {
                assert_eq!(hits.first().map(|(i, _)| *i), Some(0));
                assert_eq!(hits.get(1).map(|(i, _)| *i), Some(2));
            }
            let mut next_x = area.x;
            for (i, rect) in hits {
                let (k, v) = pairs[i];
                assert_eq!(
                    rect,
                    Rect::new(
                        next_x,
                        area.y,
                        (Span::raw(k).width() + 1 + Span::raw(v).width()) as u16,
                        1
                    )
                );
                assert!(rect.right() <= area.right());
                assert!(line.to_string().contains(&format!("{k} {v}")));
                next_x = rect.right() + 2;
            }
        }
    }

    #[test]
    fn hints_keep_primary_and_back_whole_at_sixty_columns() {
        let pairs = [
            ("Enter", "inspect"),
            ("↑↓", "select"),
            ("/", "filter"),
            ("f", "kind"),
            ("#", "refs"),
            ("Esc", "back"),
        ];
        let area = Rect::new(0, 0, 60, 1);
        let mut hits = Vec::new();
        let line = hints(area, &pairs, |index, rect| hits.push((index, rect)));
        let text = line.to_string();
        assert!(line.width() <= 60, "{text}");
        assert_eq!(hits.first().map(|(i, _)| *i), Some(0));
        assert_eq!(hits.get(1).map(|(i, _)| *i), Some(5));
        for (index, rect) in hits {
            let (k, v) = pairs[index];
            assert!(text.contains(&format!("{k} {v}")), "{text}");
            assert!(rect.right() <= area.right());
        }
    }

    #[test]
    fn field_keeps_graphemes_and_caret_within_its_cell_budget() {
        for value in ["界", "e\u{301}", "👩🏽‍💻"] {
            for n in 0..18 {
                let line = field("/", &value.repeat(9), "", true, n);
                assert!(line.width() <= usize::from(n));
                if n > 4 {
                    assert!(line.to_string().ends_with('▏'));
                }
                if n >= 8 {
                    assert!(line.to_string().contains(value));
                }
            }
        }
    }
}
