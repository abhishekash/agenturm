//! Opt-in style cells for review. Only call with synthetic, non-private fixture views.
use crate::colors;
use ratatui::{
    buffer::{Buffer, CellWidth},
    style::{Color, Modifier},
};
use serde_json::{Value, json};

fn color(color: Color) -> Value {
    match color {
        Color::Reset => Value::Null,
        Color::Rgb(r, g, b) => json!([r, g, b]),
        Color::Indexed(index) => json!({"indexed": index}),
        other => json!(format!("{other:?}")),
    }
}

pub(crate) fn capture(name: &str, buffer: &Buffer) {
    let Some(directory) = std::env::var_os("AGENTURM_UI_CAPTURE_DIR") else {
        return;
    };
    let directory = std::path::Path::new(&directory);
    std::fs::create_dir_all(directory).unwrap();
    let cells = buffer
        .content()
        .iter()
        .map(|cell| {
            json!({
                "symbol": cell.symbol(),
                "fg": color(cell.fg),
                "bg": color(cell.bg),
                "bold": cell.modifier.contains(Modifier::BOLD),
                "reverse": cell.modifier.contains(Modifier::REVERSED),
                "dim": cell.modifier.contains(Modifier::DIM),
                "underline": cell.modifier.contains(Modifier::UNDERLINED),
            })
        })
        .collect::<Vec<_>>();
    let profile = if colors() { "color" } else { "no-color" };
    let appearance =
        std::env::var("AGENTURM_UI_CAPTURE_THEME").unwrap_or_else(|_| "Observation".into());
    let suffix = if appearance == "Observation" {
        String::new()
    } else {
        format!("-{}", appearance.to_ascii_lowercase())
    };
    let path = directory.join(format!(
        "{name}-{}x{}-{profile}{suffix}.json",
        buffer.area.width, buffer.area.height
    ));
    std::fs::write(
        path,
        serde_json::to_vec_pretty(&json!({
            "name": name,
            "profile": profile,
            "theme": appearance,
            "width": buffer.area.width,
            "height": buffer.area.height,
            "cells": cells,
            "text": (0..buffer.area.height).map(|y| {
                let mut x = 0;
                let mut line = String::new();
                while x < buffer.area.width {
                    let symbol = buffer[(x, y)].symbol();
                    line.push_str(symbol);
                    x += symbol.cell_width().max(1);
                }
                line
            }).collect::<Vec<_>>().join("\n"),
        }))
        .unwrap(),
    )
    .unwrap();
}
