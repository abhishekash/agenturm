//! Trusted read-only projections of explicit native session metadata.
//! These labels are not observations, join keys, prompt previews or permissions.

#![forbid(unsafe_code)]

use std::{collections::BTreeMap, fs::File, path::Path};

#[derive(Default, Debug, PartialEq, Eq)]
pub struct SessionLabel {
    pub title: Option<String>,
    pub workspace: Option<String>,
    pub partial_title: bool,
    /// Native source's last-update clock when the provider exposes one.
    pub updated_at_unix_ns: Option<u64>,
}

pub type Labels = BTreeMap<String, SessionLabel>;

/// Optional capability for a reader to ask whether one same-owner event was
/// admitted by the pinned history. The host supplies source, worker and watermark;
/// the reader cannot choose them or read the event contents.
pub type OwnerEventLookup<'a> = dyn FnMut(&str, &str) -> bool + 'a;
pub type WitnessedRead = fn(LabelRead<'_>, &mut OwnerEventLookup<'_>) -> Labels;

/// A format can opt into a bounded owner lookup without changing the original
/// reader contract. Hosts without this capability can still call `reader.read`.
pub struct Registration {
    pub reader: Reader,
    pub witnessed: Option<WitnessedRead>,
}

/// Only owners on the pinned roster for this one configured source. A worker
/// must match exactly; absence means session-level metadata, not any worker.
pub struct LabelRead<'a> {
    pub path: &'a Path,
    pub file: &'a mut File,
    pub cursor: &'a str,
    pub owners: &'a BTreeMap<String, Option<String>>,
    pub byte_budget: &'a mut u64,
}

/// The host checks config, history, receipt, main file identity and owner before
/// display. A reader proves its native format/committed bytes and checks any
/// companion files again at delivery (e.g. a SQLite WAL). It must never
/// project prompts, commands, tool results or sidecar descriptions as titles.
pub struct Reader {
    pub format: &'static str,
    pub default_plugin: &'static str,
    pub read: fn(LabelRead<'_>) -> Labels,
    pub companions_current: Option<fn(&Path, &str) -> bool>,
}
