//! Local display metadata read from a configured harness's checkpoint.
//! A reader returns only exact requested session IDs, never transcript text.
use std::{collections::BTreeSet, path::Path};

#[derive(Clone, Default)]
pub struct SessionLabel {
    pub session: String,
    pub title: Option<String>,
    pub workspace: Option<String>,
}

pub struct SessionLabelReader {
    pub plugin_id: &'static str,
    pub read: fn(&Path, &str, &BTreeSet<&str>) -> Vec<SessionLabel>,
}
